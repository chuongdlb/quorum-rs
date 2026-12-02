//! Port of `eth/protocols/eth/discovery.go`: the `eth` ENR entry.

use super::protocol::{header_number, ForkId};
use quorum_core::blockchain::BlockChain;
use quorum_core::forkid;
use quorum_p2p::enode::LocalNode;
use quorum_p2p::enr::Entry;
use quorum_rlp::{Decodable, Encodable, ListDecoder};
use std::sync::Arc;

/// Go `enrEntry`: the ENR entry which advertises `eth` protocol on the discovery.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnrEntry {
    /// Fork identifier per EIP-2124
    pub fork_id: ForkId,
    /// Ignore additional fields (for forward compatibility).
    pub rest: Vec<Vec<u8>>,
}

impl Entry for EnrEntry {
    /// Go `ENRKey`.
    fn enr_key(&self) -> String {
        "eth".to_string()
    }

    fn encode_value(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            self.fork_id.rlp_append(o);
            for r in &self.rest {
                o.extend_from_slice(r);
            }
        });
        Ok(out)
    }

    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let mut buf = raw;
        let mut l = ListDecoder::new(&mut buf).map_err(|e| e.to_string())?;
        let fork_id = ForkId::rlp_decode(l.buf()).map_err(|e| e.to_string())?;
        let mut rest = Vec::new();
        while !l.is_empty() {
            let r = quorum_rlp::RawValue::rlp_decode(l.buf()).map_err(|e| e.to_string())?;
            rest.push(r.0);
        }
        self.fork_id = fork_id;
        self.rest = rest;
        Ok(())
    }
}

/// Go `currentENREntry`: constructs an `eth` ENR entry based on the current state of the
/// chain.
pub fn current_enr_entry(chain: &BlockChain) -> EnrEntry {
    EnrEntry {
        fork_id: ForkId(forkid::new_id(chain.config(), &chain.genesis().hash(), header_number(&chain.current_header()))),
        rest: vec![],
    }
}

/// Go `StartENRUpdater`: starts the `eth` ENR updater loop, which listens for chain head
/// events and updates the requested node record whenever a fork is passed.
pub fn start_enr_updater(chain: Arc<BlockChain>, ln: Arc<LocalNode>) {
    let Some((rx, sub)) = chain.subscribe_chain_head_event() else { return };
    // The feed delivers on a std channel: one thread stands in for the Go goroutine.
    std::thread::spawn(move || {
        let _sub = sub;
        while rx.recv().is_ok() {
            ln.set(&current_enr_entry(&chain));
        }
    });
}
