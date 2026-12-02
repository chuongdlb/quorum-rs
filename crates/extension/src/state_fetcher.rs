//! `extension/state_fetcher.go`: reads the state of a contract from the local chain, in the form
//! that is shared with the new party (the JSON `{"<address>": {"state": <account dump>}}`).

use std::rc::Rc;
use std::sync::Arc;

use quorum_common::{Address, Hash};
use quorum_core::blockchain::BlockChain;
use quorum_state::{PrivacyMetadata, StateDb};
use quorum_types::{Block, PrivateStateIdentifier};

/// Go `ChainAccessor`: the methods to fetch state and blocks from the local blockchain.
/// (`StateAt` and `State` of the Go interface are not used by the extension.)
pub trait ChainAccessor: Send + Sync {
    /// `GetBlockByHash`: retrieves a block from the local chain.
    fn get_block_by_hash(&self, hash: &Hash) -> Option<Arc<Block>>;
    /// `StateAtPSI(root, psi)`: the public and the private state of the PSI at a state root.
    fn state_at_psi(&self, root: &Hash, psi: &PrivateStateIdentifier) -> Result<(Rc<StateDb>, Rc<StateDb>), String>;
    /// `CurrentBlock`.
    fn current_block(&self) -> Arc<Block>;
}

impl ChainAccessor for BlockChain {
    fn get_block_by_hash(&self, hash: &Hash) -> Option<Arc<Block>> {
        BlockChain::get_block_by_hash(self, hash)
    }

    fn state_at_psi(&self, root: &Hash, psi: &PrivateStateIdentifier) -> Result<(Rc<StateDb>, Rc<StateDb>), String> {
        BlockChain::state_at_psi(self, root, psi).map_err(|e| e.to_string())
    }

    fn current_block(&self) -> Arc<Block> {
        BlockChain::current_block(self)
    }
}

/// Go `StateFetcher`.
pub struct StateFetcher {
    chain_accessor: Arc<dyn ChainAccessor>,
}

impl StateFetcher {
    /// `NewStateFetcher(chainAccessor)`.
    pub fn new(chain_accessor: Arc<dyn ChainAccessor>) -> StateFetcher {
        StateFetcher { chain_accessor }
    }

    pub(crate) fn chain_accessor(&self) -> &Arc<dyn ChainAccessor> {
        &self.chain_accessor
    }

    /// Go `getCurrentBlockHash`.
    pub fn get_current_block_hash(&self) -> Hash {
        self.chain_accessor.current_block().hash()
    }

    /// Go `GetAddressStateFromBlock`: the state of an address at a block, as JSON.
    pub fn get_address_state_from_block(&self, block_hash: &Hash, address: &Address, psi: &PrivateStateIdentifier) -> Result<Vec<u8>, String> {
        let private_state = self.private_state(block_hash, psi)?;
        address_state_as_json(&private_state, address)
    }

    /// Go `privateState`: the private state database for a given block hash.
    fn private_state(&self, block_hash: &Hash, psi: &PrivateStateIdentifier) -> Result<Rc<StateDb>, String> {
        let block = self.chain_accessor.get_block_by_hash(block_hash).ok_or_else(|| "block not found".to_string())?;
        let (_, private_state) = self.chain_accessor.state_at_psi(&block.root(), psi)?;
        Ok(private_state)
    }

    /// Go `GetPrivacyMetaData`.
    pub fn get_privacy_meta_data(&self, block_hash: &Hash, address: &Address, psi: &PrivateStateIdentifier) -> Result<PrivacyMetadata, String> {
        let private_state = self.private_state(block_hash, psi)?;
        match private_state.get_privacy_metadata(address)? {
            Some(pm) => Ok(pm),
            None => Err(format!("no privacy metadata data for contract {}", address.hex())),
        }
    }

    /// Go `GetStorageRoot`.
    pub fn get_storage_root(&self, block_hash: &Hash, address: &Address, psi: &PrivateStateIdentifier) -> Result<Hash, String> {
        let private_state = self.private_state(block_hash, psi)?;
        private_state.get_storage_root(address)
    }
}

/// Go `addressStateAsJson`: the state of an address, including the balance, nonce, code and
/// state data, as the JSON map `{"<0x address>": {"state": {...}}}`.
pub fn address_state_as_json(private_state: &StateDb, address_to_share: &Address) -> Result<Vec<u8>, String> {
    let (account, found) = private_state.dump_address(address_to_share);
    if !found {
        return Err("error in contract state fetch".to_string());
    }
    // `json.Marshal(map[string]AccountWithMetadata{...})`: one entry, so no key ordering to do
    let dump = serde_json::to_string(&account).map_err(|e| e.to_string())?;
    let out = format!("{{{}:{{\"state\":{}}}}}", serde_json::to_string(&address_to_share.hex()).unwrap(), dump);
    Ok(quorum_state::go_html_escape(&out).into_bytes())
}
