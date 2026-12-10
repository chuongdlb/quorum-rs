//! Port of `core/private_state_manager.go`, `default_psm.go` and `multiple_psm.go`.

use crate::mps::{
    default_private_state_metadata, DefaultPrivateStateRepository, MultiplePrivateStateRepository, PrivateStateManager, PrivateStateMetadata, PrivateStateMetadataResolver, PrivateStateRepository,
    PrivateStateType,
};
use crate::privatecache::Provider;
use base64_shim::decode_std;
use quorum_common::Hash;
use quorum_ethdb::{rawdb, Database};
use quorum_private::engine as pengine;
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{to_private_state_identifier, PrivateStateIdentifier};
use std::collections::HashMap;
use std::sync::Arc;

/// `newPrivateStateManager`: depending on isMPS returns a default (single private state) or a
/// multiple private states manager. If isMPS is true, it also does the validation to make sure
/// the target private.PrivateTransactionManager supports MPS.
pub fn new_private_state_manager(db: Arc<dyn Database>, private_cache_provider: Arc<dyn Provider>, is_mps: bool) -> Result<Arc<dyn PrivateStateManager>, String> {
    if is_mps {
        // validation
        let ptm = quorum_private::p().ok_or_else(|| "private transaction manager not available".to_string())?;
        if !ptm.has_feature(pengine::MULTIPLE_PRIVATE_STATES) {
            return Err("cannot instantiate MultiplePrivateStateManager while the transaction manager does not support multiple private states".to_string());
        }
        let groups = ptm.groups().map_err(|e| e.0)?;
        let mut resident_group_by_key: HashMap<String, Arc<PrivateStateMetadata>> = HashMap::new();
        let mut privacy_group_by_id: HashMap<PrivateStateIdentifier, Arc<PrivateStateMetadata>> = HashMap::new();
        for mut group in groups {
            if group.type_ == pengine::PRIVACY_GROUP_RESIDENT {
                // Resident group IDs come in base64 encoded, so revert to original ID
                let decoded = decode_std(&group.privacy_group_id)?;
                group.privacy_group_id = String::from_utf8_lossy(&decoded).to_string();
            }
            let psi = to_private_state_identifier(&group.privacy_group_id);
            if let Some(existing) = privacy_group_by_id.get(&psi) {
                return Err(format!("privacy groups id clash id={} existing.Name={} duplicate.Name={}", existing.id, existing.name, group.name));
            }
            privacy_group_by_id.insert(psi, Arc::new(privacy_group_to_private_state_metadata(&group)));
            if group.type_ == pengine::PRIVACY_GROUP_RESIDENT {
                for address in group.members.clone().unwrap_or_default() {
                    if let Some(existing) = resident_group_by_key.get(&address) {
                        return Err(format!("same address is part of two different groups: address={} existing.Name={} duplicate.Name={}", address, existing.name, group.name));
                    }
                    resident_group_by_key.insert(address, Arc::new(privacy_group_to_private_state_metadata(&group)));
                }
            }
        }
        Ok(Arc::new(MultiplePrivateStateManager::new(db, private_cache_provider, resident_group_by_key, privacy_group_by_id)))
    } else {
        Ok(Arc::new(DefaultPrivateStateManager::new(db, private_cache_provider)))
    }
}

fn privacy_group_to_private_state_metadata(group: &pengine::PrivacyGroup) -> PrivateStateMetadata {
    PrivateStateMetadata::new(
        to_private_state_identifier(&group.privacy_group_id),
        &group.name,
        &group.description,
        str_type_to_private_state_type(&group.type_),
        group.members.clone().unwrap_or_default(),
    )
}

fn str_type_to_private_state_type(t: &str) -> PrivateStateType {
    match t {
        pengine::PRIVACY_GROUP_LEGACY => PrivateStateType::Legacy,
        pengine::PRIVACY_GROUP_PANTHEON => PrivateStateType::Pantheon,
        _ => PrivateStateType::Resident,
    }
}

/// Minimal standard base64 decoder (Go `base64.StdEncoding.DecodeString`).
mod base64_shim {
    pub fn decode_std(s: &str) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut buf = 0u32;
        let mut bits = 0;
        let bytes = s.as_bytes();
        let mut i = 0;
        let mut pad = 0;
        while i < bytes.len() {
            let c = bytes[i];
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => {
                    pad += 1;
                    i += 1;
                    continue;
                }
                b'\r' | b'\n' => {
                    i += 1;
                    continue;
                }
                _ => return Err(format!("illegal base64 data at input byte {i}")),
            };
            if pad > 0 {
                return Err(format!("illegal base64 data at input byte {i}"));
            }
            buf = (buf << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buf >> bits) as u8);
                buf &= (1 << bits) - 1;
            }
            i += 1;
        }
        let chars = bytes.iter().filter(|b| **b != b'=' && **b != b'\r' && **b != b'\n').count();
        if (chars + pad) % 4 != 0 || (pad > 0 && pad > 2) {
            return Err(format!("illegal base64 data at input byte {}", bytes.len()));
        }
        Ok(out)
    }
}

/// `DefaultPrivateStateManager`
pub struct DefaultPrivateStateManager {
    /// Low level persistent database to store final content in
    db: Arc<dyn Database>,
    repo_cache: Arc<StateDatabase>,
    private_cache_provider: Arc<dyn Provider>,
}

impl DefaultPrivateStateManager {
    pub fn new(db: Arc<dyn Database>, private_cache_provider: Arc<dyn Provider>) -> DefaultPrivateStateManager {
        DefaultPrivateStateManager { db, repo_cache: private_cache_provider.get_cache_with_config(), private_cache_provider }
    }
}

impl PrivateStateManager for DefaultPrivateStateManager {
    fn state_repository(&self, block_hash: &Hash) -> Result<Box<dyn PrivateStateRepository>, String> {
        Ok(Box::new(DefaultPrivateStateRepository::new(self.db.clone(), self.repo_cache.clone(), self.private_cache_provider.clone(), block_hash)?))
    }

    fn check_at(&self, root: &Hash) -> Result<(), String> {
        StateDb::new(rawdb::get_private_state_root(&*self.db, root), self.repo_cache.clone()).map(|_| ())
    }

    fn trie_db(&self) -> Arc<quorum_trie::Database> {
        self.repo_cache.trie_db().clone()
    }
}

impl PrivateStateMetadataResolver for DefaultPrivateStateManager {
    fn resolve_for_managed_party(&self, _managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String> {
        Ok(default_private_state_metadata())
    }

    fn resolve_for_user_context(&self, psi: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String> {
        let psi = psi.cloned().unwrap_or_else(PrivateStateIdentifier::default_psi);
        Ok(Arc::new(PrivateStateMetadata::new(psi, "", "", PrivateStateType::Resident, Vec::new())))
    }

    fn psis(&self) -> Vec<PrivateStateIdentifier> {
        vec![PrivateStateIdentifier::default_psi()]
    }

    fn not_include_any(&self, _psm: &PrivateStateMetadata, _managed_parties: &[String]) -> bool {
        // with default implementation, all managedParties are members of the psm
        false
    }
}

/// `MultiplePrivateStateManager`
pub struct MultiplePrivateStateManager {
    /// Low level persistent database to store final content in
    db: Arc<dyn Database>,
    private_states_trie_cache: Arc<StateDatabase>,
    private_cache_provider: Arc<dyn Provider>,

    resident_group_by_key: HashMap<String, Arc<PrivateStateMetadata>>,
    privacy_group_by_id: HashMap<PrivateStateIdentifier, Arc<PrivateStateMetadata>>,
}

impl MultiplePrivateStateManager {
    pub fn new(
        db: Arc<dyn Database>,
        private_cache_provider: Arc<dyn Provider>,
        resident_group_by_key: HashMap<String, Arc<PrivateStateMetadata>>,
        privacy_group_by_id: HashMap<PrivateStateIdentifier, Arc<PrivateStateMetadata>>,
    ) -> MultiplePrivateStateManager {
        MultiplePrivateStateManager { db, private_states_trie_cache: private_cache_provider.get_cache_with_config(), private_cache_provider, resident_group_by_key, privacy_group_by_id }
    }
}

impl PrivateStateManager for MultiplePrivateStateManager {
    fn state_repository(&self, block_hash: &Hash) -> Result<Box<dyn PrivateStateRepository>, String> {
        let private_states_trie_root = rawdb::get_private_states_trie_root(&*self.db, block_hash);
        Ok(Box::new(MultiplePrivateStateRepository::new(self.db.clone(), self.private_states_trie_cache.clone(), private_states_trie_root, self.private_cache_provider.clone())?))
    }

    fn check_at(&self, root: &Hash) -> Result<(), String> {
        StateDb::new(rawdb::get_private_states_trie_root(&*self.db, root), self.private_states_trie_cache.clone()).map(|_| ())
    }

    fn trie_db(&self) -> Arc<quorum_trie::Database> {
        self.private_states_trie_cache.trie_db().clone()
    }
}

impl PrivateStateMetadataResolver for MultiplePrivateStateManager {
    fn resolve_for_managed_party(&self, managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String> {
        self.resident_group_by_key.get(managed_party).cloned().ok_or_else(|| format!("unable to find private state metadata for managed party {managed_party}"))
    }

    fn resolve_for_user_context(&self, psi: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String> {
        let psi = psi.cloned().unwrap_or_else(PrivateStateIdentifier::default_psi);
        self.privacy_group_by_id.get(&psi).cloned().ok_or_else(|| format!("unable to find private state for context psi {psi}"))
    }

    fn psis(&self) -> Vec<PrivateStateIdentifier> {
        self.privacy_group_by_id.keys().cloned().collect()
    }

    fn not_include_any(&self, psm: &PrivateStateMetadata, managed_parties: &[String]) -> bool {
        psm.not_include_any(managed_parties)
    }
}
