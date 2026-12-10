//! Port of `qbft/core/qbft_msg_set.go`: the per-view set of QBFT messages, one per source.
//!
//! Differences from Go:
//! * Go keeps the messages in a map, so `Values` (and everything built from it: committed
//!   seals, justifications, prepared prepares) comes out in a random order on every call. Here
//!   the messages are ordered by source address; every order Rust produces is one Go can
//!   produce.
//! * Go's `messagesMu` is not needed: every set is owned by the core state behind
//!   `currentMutex` (or by a `Request` cloned from it).

use std::collections::BTreeMap;
use std::fmt;

use quorum_common::{Address, U256};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};

use crate::qbft_types::{Msg, QbftMessage};
use crate::types::View;
use crate::validator::ValidatorSet;

/// Go `qbftMsgSet`.
#[derive(Clone)]
pub struct QbftMsgSet {
    view: View,
    /// Go `valSet` (not encoded; nil after `DecodeRLP`).
    val_set: Option<ValidatorSet>,
    messages: BTreeMap<Address, Msg>,
}

impl QbftMsgSet {
    /// Go `newQBFTMsgSet`: an empty set at view {0, 0}.
    pub fn new(val_set: ValidatorSet) -> QbftMsgSet {
        QbftMsgSet { view: View::new(U256::ZERO, U256::ZERO), val_set: Some(val_set), messages: BTreeMap::new() }
    }

    /// Go `View`.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// The validator set the set was created with (Go field `valSet`).
    pub fn val_set(&self) -> Option<&ValidatorSet> {
        self.val_set.as_ref()
    }

    /// Go `Add`: stores (or replaces) the message of its source. Never fails.
    pub fn add(&mut self, msg: Msg) -> Result<(), quorum_consensus::Error> {
        self.messages.insert(msg.source(), msg);
        Ok(())
    }

    /// Go `Values`.
    pub fn values(&self) -> Vec<&Msg> {
        self.messages.values().collect()
    }

    /// Go `Size`.
    pub fn size(&self) -> usize {
        self.messages.len()
    }

    /// Go `Get`.
    pub fn get(&self, addr: &Address) -> Option<&Msg> {
        self.messages.get(addr)
    }

    /// The source addresses (Go ranges over the `messages` map keys directly).
    pub(crate) fn addresses(&self) -> impl Iterator<Item = &Address> {
        self.messages.keys()
    }
}

impl fmt::Display for QbftMsgSet {
    /// Go `String`: `[addr1, addr2, ...]` (sources, checksummed).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addresses: Vec<String> = self.messages.values().map(|v| v.source().to_string()).collect();
        write!(f, "[{}]", addresses.join(", "))
    }
}

impl fmt::Debug for QbftMsgSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QbftMsgSet{{view: {}, messages: {}}}", self.view, self)
    }
}

impl Encodable for QbftMsgSet {
    /// Go `EncodeRLP`: `[view, [[address, msg], ...]]` (the validator set is not encoded).
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.view.rlp_append(o);
            encode_list(o, |o| {
                for (k, v) in &self.messages {
                    encode_list(o, |o| {
                        k.rlp_append(o);
                        v.rlp_append(o);
                    });
                }
            });
        });
    }
}

impl Decodable for QbftMsgSet {
    /// Go `DecodeRLP`. A value of size 0 decodes to an empty set. Go decodes the message slots
    /// into the `qbfttypes.QBFTMessage` interface, which its rlp package refuses for any
    /// interface with methods, so a set holding at least one message never decodes; that error
    /// is reproduced (after the address of the first entry decoded, as in Go).
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let (kind, content, rest) = quorum_rlp::split(buf)?;
        if kind == quorum_rlp::Kind::Byte || content.is_empty() {
            *buf = rest;
            return Ok(QbftMsgSet { view: View::default(), val_set: None, messages: BTreeMap::new() });
        }
        let mut l = ListDecoder::new(buf)?;
        let view: View = l.next()?;
        let mut entries = ListDecoder::new(l.buf())?;
        if !entries.is_empty() {
            let mut e = ListDecoder::new(entries.buf())?;
            let _address: Address = e.next()?;
            return Err(quorum_rlp::Error::Custom("rlp: type qbfttypes.QBFTMessage is not RLP-serializable".into()));
        }
        entries.finish()?;
        l.finish()?;
        Ok(QbftMsgSet { view, val_set: None, messages: BTreeMap::new() })
    }
}
