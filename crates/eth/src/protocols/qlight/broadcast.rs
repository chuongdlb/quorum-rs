//! Port of `eth/protocols/qlight/broadcast.go`: the block write loop of the qlight server.

use super::peer::{BlockPropagation, Peer};
use std::sync::Arc;
use tokio::sync::mpsc::Receiver;

impl Peer {
    /// Go `broadcastBlocksQLightServer`: writes the queued blocks to the remote peer, each
    /// preceded by the private data of the peer's private state, if there is any.
    pub(crate) async fn broadcast_blocks_qlight_server(self: Arc<Self>, mut queued_blocks: Receiver<BlockPropagation>) {
        loop {
            tokio::select! {
                Some(prop) = queued_blocks.recv() => {
                    if let Some(bpd) = prop.block_private_data {
                        if bpd.psi.to_string() == self.qlight_psi() {
                            if let Err(e) = self.send_block_private_data(vec![bpd]).await {
                                quorum_log::error!("Error occurred while sending private data msg", "peer" => crate::handler::short_id(self.id()), "err" => e.to_string());
                                return;
                            }
                        } else {
                            quorum_log::error!("PSI mismatch for block private data", "peer" => crate::handler::short_id(self.id()), "bpdPSI" => bpd.psi.to_string(), "peerPSI" => self.qlight_psi());
                        }
                    }
                    if self.send_new_block(&prop.block, prop.td).await.is_err() {
                        return;
                    }
                    quorum_log::trace!("Propagated block", "peer" => crate::handler::short_id(self.id()), "number" => prop.block.number_u64(), "hash" => format!("{:#x}", prop.block.hash()), "td" => prop.td.to_string());
                }
                _ = self.term().wait() => return,
            }
        }
    }
}
