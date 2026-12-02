//! Port of `core/state/iterator.go`.

use crate::account::Account;
use crate::statedb::StateDb;
use quorum_common::{Hash, EMPTY_CODE_HASH};
use quorum_trie::NodeIterator as TrieNodeIterator;
use std::sync::Arc;

/// NodeIterator is an iterator to traverse the entire state trie post-order, including all of
/// the contract code and contract state tries.
pub struct NodeIterator<'a> {
    /// State being iterated
    state: Option<&'a StateDb>,
    /// Primary iterator for the global state trie
    state_it: Option<Box<dyn TrieNodeIterator>>,
    /// Secondary iterator for the data trie of a contract
    data_it: Option<Box<dyn TrieNodeIterator>>,

    /// Hash of the node containing the account
    account_hash: Hash,
    /// Hash of the contract source code
    code_hash: Hash,
    /// Source code associated with a contract
    code: Option<Arc<Vec<u8>>>,

    /// Hash of the current entry being iterated (zero if not standalone)
    pub hash: Hash,
    /// Hash of the first full ancestor node (zero if current is the root)
    pub parent: Hash,

    /// Failure set in case of an internal error in the iterator
    pub error: Option<String>,
}

impl<'a> NodeIterator<'a> {
    /// NewNodeIterator creates an post-order state node iterator.
    pub fn new(state: &'a StateDb) -> NodeIterator<'a> {
        NodeIterator {
            state: Some(state),
            state_it: None,
            data_it: None,
            account_hash: Hash::ZERO,
            code_hash: Hash::ZERO,
            code: None,
            hash: Hash::ZERO,
            parent: Hash::ZERO,
            error: None,
        }
    }

    /// Next moves the iterator to the next node, returning whether there are any further
    /// nodes. In case of an internal error this method returns false and sets `error`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> bool {
        // If the iterator failed previously, don't do anything
        if self.error.is_some() {
            return false;
        }
        // Otherwise step forward with the iterator and report any errors
        if let Err(e) = self.step() {
            self.error = Some(e);
            return false;
        }
        self.retrieve()
    }

    /// step moves the iterator to the next entry of the state trie.
    fn step(&mut self) -> Result<(), String> {
        // Abort if we reached the end of the iteration
        let state = match self.state {
            None => return Ok(()),
            Some(s) => s,
        };
        // Initialize the iterator if we've just started
        if self.state_it.is_none() {
            self.state_it = Some(state.inner.borrow_mut().trie.node_iterator(&[]));
        }
        // If we had data nodes previously, we surely have at least state nodes
        if let Some(d) = &mut self.data_it {
            if !d.next(true) {
                if let Some(e) = d.error() {
                    return Err(e.to_string());
                }
                self.data_it = None;
            }
            return Ok(());
        }
        // If we had source code previously, discard that
        if self.code.is_some() {
            self.code = None;
            return Ok(());
        }
        // Step to the next state trie node, terminating if we're out of nodes
        let sit = self.state_it.as_mut().unwrap();
        if !sit.next(true) {
            if let Some(e) = sit.error() {
                return Err(e.to_string());
            }
            self.state = None;
            self.state_it = None;
            return Ok(());
        }
        // If the state trie node is an internal entry, leave as is
        if !sit.leaf() {
            return Ok(());
        }
        // Otherwise we've reached an account node, initiate data iteration
        let account: Account = quorum_rlp::decode(sit.leaf_blob()).map_err(|e| e.to_string())?;
        let leaf_key = sit.leaf_key();
        let db = state.database();
        let mut data_trie = db
            .open_storage_trie(&Hash::from_slice(&leaf_key), account.root)
            .map_err(|e| e.to_string())?;
        let mut dit = data_trie.node_iterator(&[]);
        self.data_it = if dit.next(true) { Some(dit) } else { None };
        if account.code_hash != EMPTY_CODE_HASH.0 {
            self.code_hash = Hash::from_slice(&account.code_hash);
            let addr_hash = Hash::from_slice(&leaf_key);
            let code = db
                .contract_code(&addr_hash, &Hash::from_slice(&account.code_hash))
                .map_err(|e| format!("code {}: {}", hex::encode(&account.code_hash), e))?;
            self.code = Some(code);
        }
        self.account_hash = self.state_it.as_ref().unwrap().parent();
        Ok(())
    }

    /// retrieve pulls and caches the current state entry the iterator is traversing. The
    /// method returns whether there are any more data left for inspection.
    fn retrieve(&mut self) -> bool {
        // Clear out any previously set values
        self.hash = Hash::ZERO;

        // If the iteration's done, return no available data
        if self.state.is_none() {
            return false;
        }
        // Otherwise retrieve the current entry
        if let Some(d) = &self.data_it {
            self.hash = d.hash();
            self.parent = d.parent();
            if self.parent == Hash::ZERO {
                self.parent = self.account_hash;
            }
        } else if self.code.is_some() {
            self.hash = self.code_hash;
            self.parent = self.account_hash;
        } else if let Some(s) = &self.state_it {
            self.hash = s.hash();
            self.parent = s.parent();
        }
        true
    }
}
