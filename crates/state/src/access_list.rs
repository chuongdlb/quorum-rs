//! Port of `core/state/access_list.go`.

use quorum_common::{Address, Hash};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Default)]
pub struct AccessList {
    addresses: HashMap<Address, i64>,
    slots: Vec<HashSet<Hash>>,
}

impl AccessList {
    #[cfg(test)]
    pub(crate) fn addresses(&self) -> impl Iterator<Item = &Address> {
        self.addresses.keys()
    }
    #[cfg(test)]
    pub(crate) fn slots_of(&self, a: &Address) -> Option<&HashSet<Hash>> {
        match self.addresses.get(a) {
            Some(&i) if i >= 0 => self.slots.get(i as usize),
            _ => None,
        }
    }
    #[cfg(test)]
    pub(crate) fn slots_len(&self) -> usize {
        self.slots.len()
    }

    pub fn new() -> AccessList {
        AccessList::default()
    }

    /// ContainsAddress returns true if the address is in the access list.
    pub fn contains_address(&self, address: &Address) -> bool {
        self.addresses.contains_key(address)
    }

    /// Contains checks if a slot within an account is present in the access list, returning
    /// separate flags for the presence of the account and the slot respectively.
    pub fn contains(&self, address: &Address, slot: &Hash) -> (bool, bool) {
        match self.addresses.get(address) {
            None => (false, false),
            Some(-1) => (true, false),
            Some(&idx) => (true, self.slots[idx as usize].contains(slot)),
        }
    }

    /// AddAddress adds an address to the access list, and returns 'true' if the operation
    /// caused a change (addr was not previously in the list).
    pub fn add_address(&mut self, address: Address) -> bool {
        if self.addresses.contains_key(&address) {
            return false;
        }
        self.addresses.insert(address, -1);
        true
    }

    /// AddSlot adds the specified (addr, slot) combo to the access list. Returns
    /// (address added, slot added).
    pub fn add_slot(&mut self, address: Address, slot: Hash) -> (bool, bool) {
        let present = self.addresses.get(&address).copied();
        match present {
            None | Some(-1) => {
                self.addresses.insert(address, self.slots.len() as i64);
                let mut m = HashSet::new();
                m.insert(slot);
                self.slots.push(m);
                (present.is_none(), true)
            }
            Some(idx) => {
                let m = &mut self.slots[idx as usize];
                if m.insert(slot) {
                    (false, true)
                } else {
                    (false, false)
                }
            }
        }
    }

    /// DeleteSlot removes an (address, slot)-tuple from the access list. Must be performed in
    /// the order the additions happened.
    pub fn delete_slot(&mut self, address: &Address, slot: &Hash) {
        let idx = match self.addresses.get(address) {
            Some(&i) => i,
            None => panic!("reverting slot change, address not present in list"),
        };
        let m = &mut self.slots[idx as usize];
        m.remove(slot);
        // If that was the last (first) slot, remove it
        if m.is_empty() {
            self.slots.truncate(idx as usize);
            self.addresses.insert(*address, -1);
        }
    }

    /// DeleteAddress removes an address from the access list.
    pub fn delete_address(&mut self, address: &Address) {
        self.addresses.remove(address);
    }
}
