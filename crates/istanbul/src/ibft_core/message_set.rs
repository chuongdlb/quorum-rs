//! Port of `ibft/core/message_set.go`.
//!
//! Go guards `messages` with `messagesMu`. A message set is only reachable through the core
//! state (behind the core's state mutex, see `core.rs`) and is mutated through `&mut`, so the
//! borrow checker gives the exclusion `messagesMu` provides in Go.

use std::collections::HashMap;
use std::fmt;

use quorum_common::{Address, U256};
use quorum_consensus::Error;

use crate::errors::ERR_UNAUTHORIZED_ADDRESS;
use crate::ibft_types::Message;
use crate::types::View;
use crate::validator::ValidatorSet;

/// Go `messageSet`: the messages of one kind (PREPARE, COMMIT or ROUND-CHANGE of one round),
/// at most one per validator.
pub struct MessageSet {
    pub(crate) view: View,
    /// `None` only for a set produced by `roundState.DecodeRLP` (Go leaves the interface nil;
    /// using such a set panics in Go as it does here).
    pub(crate) val_set: Option<ValidatorSet>,
    pub(crate) messages: HashMap<Address, Message>,
}

impl MessageSet {
    /// Go `newMessageSet`: construct a new message set to accumulate messages for given
    /// sequence/view number.
    pub fn new(val_set: ValidatorSet) -> MessageSet {
        MessageSet { view: View { round: U256::ZERO, sequence: U256::ZERO }, val_set: Some(val_set), messages: HashMap::new() }
    }

    /// The zero `messageSet` Go's RLP decoder allocates (no exported fields).
    pub(crate) fn decoded() -> MessageSet {
        MessageSet { view: View::default(), val_set: None, messages: HashMap::new() }
    }

    /// Go `View`.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Go `Add`.
    pub fn add(&mut self, msg: Message) -> Result<(), Error> {
        self.verify(&msg)?;
        self.add_verified_message(msg)
    }

    /// Go `Values` (map iteration order, unspecified as in Go).
    pub fn values(&self) -> Vec<&Message> {
        self.messages.values().collect()
    }

    /// Go `Size`.
    pub fn size(&self) -> usize {
        self.messages.len()
    }

    /// Go `Get`.
    pub fn get(&self, addr: &Address) -> Option<&Message> {
        self.messages.get(addr)
    }

    /// Go `verify`: the message must come from one of the validators.
    fn verify(&self, msg: &Message) -> Result<(), Error> {
        let val_set = self.val_set.as_ref().expect("invalid memory address or nil pointer dereference: nil validator set");
        // verify if the message comes from one of the validators
        if val_set.get_by_address(&msg.address).1.is_none() {
            return Err(ERR_UNAUTHORIZED_ADDRESS());
        }
        // Go does not check the view number and sequence number here either.
        Ok(())
    }

    /// Go `addVerifiedMessage`.
    fn add_verified_message(&mut self, msg: Message) -> Result<(), Error> {
        self.messages.insert(msg.address, msg);
        Ok(())
    }
}

impl fmt::Display for MessageSet {
    /// Go `String`: `[addr, addr, ...]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addresses: Vec<String> = self.messages.values().map(|v| v.address.to_string()).collect();
        write!(f, "[{}]", addresses.join(", "))
    }
}
