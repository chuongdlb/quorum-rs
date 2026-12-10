//! `extension/privacyExtension`: the part of the contract extension that runs inside the state
//! processor. When a block carries a `StateShared` log of a management contract, the node that
//! was named as the recipient fetches the shared state of the extended contract from the PTM and
//! writes it into its private state; the nodes that already hold the contract only update the
//! privacy metadata and the managed parties.
//!
//! The processor reaches this through [`quorum_core::blockchain::BlockChain::populate_set_private_state`]
//! (Go `bc.PopulateSetPrivateState(DefaultExtensionHandler.CheckExtensionAndSetPrivateState)`):
//! `chain.populate_set_private_state(Some(handler.set_private_state_hook()))`. The hook exists
//! in `quorum_core`; nothing is missing there.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use num_bigint::BigInt;
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_core::mps::PrivateStateMetadataResolver;
use quorum_private::engine::{ExtraMetadata, PrivacyFlagType};
use quorum_private::PrivateTransactionManager;
use quorum_state::{new_state_privacy_metadata, PrivacyMetadata, StateDb};
use quorum_types::{Log, PrivateStateIdentifier};

use crate::contract::{log_has_topic, unpack_state_shared_log, STATE_SHARED_TOPIC_HASH};

/// `extensionContracts.AccountWithMetadata`: `{"state": <DumpAccount>}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountWithMetadata {
    pub state: DumpedAccount,
}

/// The members of a `state.DumpAccount` that the state setter reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DumpedAccount {
    pub balance: String,
    pub nonce: u64,
    pub root: String,
    pub code_hash: String,
    pub code: String,
    pub storage: HashMap<Hash, String>,
}

/// Go `json` field lookup: exact name first, then a case-insensitive match.
fn field<'a>(o: &'a serde_json::Map<String, serde_json::Value>, name: &str) -> Option<&'a serde_json::Value> {
    o.get(name).or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
}

fn type_err(what: &str, ty: &str) -> String {
    format!("json: cannot unmarshal {what} into Go struct field of type {ty}")
}

/// A string member (`null` leaves the zero value, any other type is an error).
fn string_field(o: &serde_json::Map<String, serde_json::Value>, name: &str) -> Result<String, String> {
    match field(o, name) {
        None | Some(serde_json::Value::Null) => Ok(String::new()),
        Some(serde_json::Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(type_err(name, "string")),
    }
}

/// `hexutil.UnmarshalFixedText`: `0x` (or `0X`) and exactly `2 * size` hex digits.
fn fixed_hex(s: &str, size: usize) -> Result<Vec<u8>, String> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).ok_or_else(|| "hex string without 0x prefix".to_string())?;
    if h.len() != 2 * size {
        return Err("hex string has invalid length".to_string());
    }
    hex::decode(h).map_err(|e| e.to_string())
}

/// Parses the state data of a share, `json.Unmarshal(stateData, &map[string]AccountWithMetadata)`.
/// Like Go's decoder the members are matched case-insensitively, unknown members are ignored,
/// `null` leaves the zero value, and a value of the wrong type (or a storage key that is not a
/// `0x` prefixed 32 byte hex string) fails the whole document.
pub fn parse_account_dump(data: &[u8]) -> Result<HashMap<String, AccountWithMetadata>, String> {
    let v: serde_json::Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
    let obj = match v {
        serde_json::Value::Object(o) => o,
        serde_json::Value::Null => return Ok(HashMap::new()),
        _ => return Err("json: cannot unmarshal into Go value of type map[string]extensionContracts.AccountWithMetadata".to_string()),
    };
    let mut out = HashMap::new();
    for (k, v) in obj {
        let mut acc = AccountWithMetadata::default();
        match v {
            serde_json::Value::Null => {}
            serde_json::Value::Object(av) => match field(&av, "state") {
                None | Some(serde_json::Value::Null) => {}
                Some(serde_json::Value::Object(st)) => {
                    acc.state.balance = string_field(st, "balance")?;
                    acc.state.nonce = match field(st, "nonce") {
                        None | Some(serde_json::Value::Null) => 0,
                        Some(n) => n.as_u64().ok_or_else(|| type_err("nonce", "uint64"))?,
                    };
                    acc.state.root = string_field(st, "root")?;
                    acc.state.code_hash = string_field(st, "codeHash")?;
                    acc.state.code = string_field(st, "code")?;
                    match field(st, "storage") {
                        None | Some(serde_json::Value::Null) => {}
                        Some(serde_json::Value::Object(storage)) => {
                            for (sk, sv) in storage {
                                let kb = fixed_hex(sk, 32)?;
                                let val = match sv {
                                    serde_json::Value::String(s) => s.clone(),
                                    serde_json::Value::Null => String::new(),
                                    _ => return Err(type_err("storage", "string")),
                                };
                                acc.state.storage.insert(Hash::from_slice(&kb), val);
                            }
                        }
                        Some(_) => return Err(type_err("storage", "map")),
                    }
                    // `Address *common.Address` and `SecureKey hexutil.Bytes`: only validated
                    match field(st, "address") {
                        None | Some(serde_json::Value::Null) => {}
                        Some(serde_json::Value::String(s)) => {
                            fixed_hex(s, 20)?;
                        }
                        Some(_) => return Err(type_err("address", "common.Address")),
                    }
                    match field(st, "key") {
                        None | Some(serde_json::Value::Null) => {}
                        Some(serde_json::Value::String(s)) => {
                            quorum_common::hexutil::decode(s).map_err(|e| e.to_string())?;
                        }
                        Some(_) => return Err(type_err("key", "hexutil.Bytes")),
                    }
                }
                Some(_) => return Err(type_err("state", "state.DumpAccount")),
            },
            _ => return Err(type_err("value", "extensionContracts.AccountWithMetadata")),
        }
        out.insert(k, acc);
    }
    Ok(out)
}

/// `common.Hex2Bytes`: `hex.DecodeString` ignoring the error (the decoded prefix is returned).
fn hex2bytes(s: &str) -> Vec<u8> {
    quorum_common::bytes::hex2bytes(s)
}

/// Go `setState`: writes the dumped accounts, one by one, into the private state.
pub fn set_state(
    private_state: &StateDb,
    accounts: &HashMap<String, AccountWithMetadata>,
    privacy_metadata: &PrivacyMetadata,
    managed_parties: Option<&[String]>,
) -> bool {
    log::debug!("Extension: set private state explicitly from state dump");
    for (key, value) in accounts {
        let state_dump = &value.state;
        let contract_address = Address::from_hex(key);

        private_state.create_account(&contract_address);
        // big.Int.SetString(s, 10)
        let new_balance = match parse_decimal(&state_dump.balance) {
            Some(b) => b,
            None => {
                log::error!("could not set address balance address={key} balance={}", state_dump.balance);
                return false;
            }
        };
        private_state.set_balance(&contract_address, &new_balance);
        private_state.set_nonce(&contract_address, state_dump.nonce);
        private_state.set_code(&contract_address, hex2bytes(&state_dump.code));
        for (key_store, value_store) in &state_dump.storage {
            private_state.set_state(&contract_address, key_store, &Hash::from_hex(value_store));
        }
        if !privacy_metadata.privacy_flag.is_standard_private() {
            private_state.set_privacy_metadata(&contract_address, Some(privacy_metadata.clone()));
        }
        if let Some(parties) = managed_parties {
            private_state.set_managed_parties(&contract_address, parties.to_vec());
        }
    }
    true
}

/// `new(big.Int).SetString(s, 10)` for a state balance (non negative, at most 256 bits: the
/// balance of an account is a `uint256`).
pub(crate) fn parse_decimal(s: &str) -> Option<U256> {
    let digits = s.strip_prefix('+').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: BigInt = digits.parse().ok()?;
    let (_, bytes) = n.to_bytes_be();
    if bytes.len() > 32 {
        return None;
    }
    Some(U256::from_be_slice(&bytes))
}

/// Go `setPrivacyMetadata`: updates the privacy metadata of a contract that already exists.
pub fn set_privacy_metadata(private_state: &StateDb, address: &Address, hash: &str) {
    let privacy_metadata = match private_state.get_privacy_metadata(address) {
        Ok(Some(pm)) => pm,
        _ => return,
    };
    if privacy_metadata.privacy_flag.is_standard_private() {
        return;
    }
    let ptm_hash = match quorum_common::base64_to_encrypted_payload_hash(hash) {
        Ok(h) => h,
        Err(e) => {
            log::error!("setting privacy metadata failed err={e}");
            return;
        }
    };
    let pm = new_state_privacy_metadata(ptm_hash, privacy_metadata.privacy_flag);
    private_state.set_privacy_metadata(address, Some(pm));
}

/// Go `setManagedParties`.
pub fn set_managed_parties(ptm: &dyn PrivateTransactionManager, private_state: &StateDb, address: &Address, hash: &str) {
    let existing = match private_state.get_managed_parties(address) {
        Ok(p) => p,
        Err(_) => return,
    };
    let ptm_hash = match quorum_common::base64_to_encrypted_payload_hash(hash) {
        Ok(h) => h,
        Err(e) => {
            log::error!("setting privacy metadata failed err={e}");
            return;
        }
    };
    let managed = ptm.receive(&ptm_hash).map(|(_, mp, _, _)| mp).unwrap_or_default();
    let managed_refs: Vec<&str> = managed.iter().map(|s| s.as_str()).collect();
    let new_managed = quorum_common::slice::append_skip_duplicates(&existing, &managed_refs);
    private_state.set_managed_parties(address, new_managed);
}

/// Go `logContainsExtensionTopic`.
pub fn log_contains_extension_topic(received_log: &Log) -> bool {
    received_log.topics.len() == 1 && log_has_topic(received_log, STATE_SHARED_TOPIC_HASH)
}

/// Go `validateAccountsExist`: all the expected accounts are in the map and no other.
pub fn validate_accounts_exist(expected: &[Address], actual: &HashMap<String, AccountWithMetadata>) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    expected.iter().all(|a| actual.contains_key(&a.hex()))
}

/// Go `ExtensionHandler`.
pub struct ExtensionHandler {
    ptm: Arc<dyn PrivateTransactionManager>,
    psmr: RwLock<Option<Arc<dyn PrivateStateMetadataResolver>>>,
    is_multitenant: AtomicBool,
}

/// What `FetchStateData` returns for a share that is for this node.
pub struct FetchedState {
    pub managed_parties: Vec<String>,
    pub accounts: HashMap<String, AccountWithMetadata>,
    pub privacy_metadata: PrivacyMetadata,
}

impl ExtensionHandler {
    /// `NewExtensionHandler(transactionManager)`.
    pub fn new(ptm: Arc<dyn PrivateTransactionManager>) -> ExtensionHandler {
        ExtensionHandler { ptm, psmr: RwLock::new(None), is_multitenant: AtomicBool::new(false) }
    }

    /// `SupportMultitenancy`.
    pub fn support_multitenancy(&self, b: bool) {
        self.is_multitenant.store(b, Ordering::SeqCst);
    }

    /// `SetPSMR`.
    pub fn set_psmr(&self, psmr: Arc<dyn PrivateStateMetadataResolver>) {
        *self.psmr.write().unwrap() = Some(psmr);
    }

    /// The function to give to `BlockChain::populate_set_private_state`.
    pub fn set_private_state_hook(self: &Arc<Self>) -> quorum_core::blockchain::SetPrivateState {
        let me = self.clone();
        Arc::new(move |logs: &[Log], private_state: &StateDb, psi: &PrivateStateIdentifier| me.check_extension_and_set_private_state(logs, private_state, psi))
    }

    /// Go `CheckExtensionAndSetPrivateState`.
    pub fn check_extension_and_set_private_state(&self, tx_logs: &[Log], private_state: &StateDb, psi: &PrivateStateIdentifier) {
        let mut extra_meta_data_updated = false;
        for tx_log in tx_logs {
            if !log_contains_extension_topic(tx_log) {
                continue;
            }
            // this is a direct state share
            let (address, hash, uuid) = match unpack_state_shared_log(&tx_log.data) {
                Ok(v) => v,
                Err(_) => continue,
            };

            // check if state exists for the extension address. If yes then skip processing
            if !private_state.get_code(&address).is_empty() {
                if extra_meta_data_updated {
                    continue;
                }
                // check the privacy flag of the contract. if its other than 0 then need to
                // update the privacy metadata for the contract
                set_privacy_metadata(private_state, &address, &hash);
                if self.is_multitenant.load(Ordering::SeqCst) {
                    set_managed_parties(&*self.ptm, private_state, &address, &hash);
                }
                extra_meta_data_updated = true;
            } else {
                let fetched = match self.fetch_state_data(&tx_log.address, &hash, &uuid, psi) {
                    Some(f) => f,
                    None => continue,
                };
                let managed_parties = if self.is_multitenant.load(Ordering::SeqCst) { Some(fetched.managed_parties) } else { None };
                if !validate_accounts_exist(&[address], &fetched.accounts) {
                    log::error!("Account mismatch expected={:?} found={:?}", address, fetched.accounts.keys().collect::<Vec<_>>());
                    continue;
                }
                let snapshot_id = private_state.snapshot();
                if !set_state(private_state, &fetched.accounts, &fetched.privacy_metadata, managed_parties.as_deref()) {
                    private_state.revert_to_snapshot(snapshot_id);
                }
            }
        }
    }

    /// Go `FetchStateData`.
    pub fn fetch_state_data(&self, address: &Address, hash: &str, uuid: &str, psi: &PrivateStateIdentifier) -> Option<FetchedState> {
        if !self.uuid_is_own(address, uuid, psi) {
            return None;
        }
        let (managed_parties, state_data, privacy_metadata) = match self.fetch_data_from_ptm(hash) {
            Some(v) => v,
            None => {
                // there is nothing to do here, the state wasn't shared with us
                log::error!("Extension: No state shared with us");
                return None;
            }
        };
        let accounts = match parse_account_dump(&state_data) {
            Ok(a) => a,
            Err(_) => {
                log::error!("Extension: Could not unmarshal data");
                return None;
            }
        };
        Some(FetchedState { managed_parties, accounts, privacy_metadata })
    }

    /// Go `FetchDataFromPTM`.
    pub fn fetch_data_from_ptm(&self, hash: &str) -> Option<(Vec<String>, Vec<u8>, PrivacyMetadata)> {
        // the error of the conversion is ignored in Go: the zero hash is used
        let ptm_hash = quorum_common::base64_to_encrypted_payload_hash(hash).unwrap_or_default();
        let received = self.ptm.receive(&ptm_hash);
        // Go checks the data before the error
        let state_data = match &received {
            Ok((_, _, Some(d), _)) => d.clone(),
            Ok(_) => {
                log::error!("No state data found in PTM ptm hash={hash}");
                return None;
            }
            Err(_) => {
                log::error!("No state data found in PTM ptm hash={hash}");
                return None;
            }
        };
        let (_, managed_parties, _, extra) = received.ok()?;
        let flag: PrivacyFlagType = extra.map(|e: ExtraMetadata| e.privacy_flag).unwrap_or_default();
        Some((managed_parties, state_data, new_state_privacy_metadata(ptm_hash, flag)))
    }

    /// Go `UuidIsOwn`: the uuid of the approval was generated by this node (for this PSI) from
    /// the address of the extended contract.
    pub fn uuid_is_own(&self, address: &Address, uuid: &str, psi: &PrivateStateIdentifier) -> bool {
        if uuid.is_empty() {
            // we never called accept
            log::warn!("Extension: State shared by accept never called");
            return false;
        }
        let encrypted_tx_hash: EncryptedPayloadHash = quorum_common::bytes_to_encrypted_payload_hash(&quorum_common::bytes::from_hex(uuid));
        match self.ptm.is_sender(&encrypted_tx_hash) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                log::debug!("Extension: could not determine if we are sender err={e}");
                return false;
            }
        }
        let (sender_public_key, _, encrypted_payload, _) = match self.ptm.receive(&encrypted_tx_hash) {
            Ok(v) => v,
            Err(e) => {
                log::debug!("Extension: payload not found err={e}");
                return false;
            }
        };
        // check the given PSI is same as PSI of sender key
        let psmr = match self.psmr.read().unwrap().clone() {
            Some(p) => p,
            None => return false,
        };
        let sender_psm = match psmr.resolve_for_managed_party(&sender_public_key) {
            Ok(p) => p,
            Err(e) => {
                log::debug!("Extension: unable to determine sender public key PSI err={e}");
                return false;
            }
        };
        if sender_psm.id != *psi {
            // sender was another tenant on this node; not an error case
            return false;
        }
        let payload: quorum_common::DecryptRequest = match serde_json::from_slice(&encrypted_payload.unwrap_or_default()) {
            Ok(p) => p,
            Err(e) => {
                log::debug!("Extension: payload unmarshal failed err={e}");
                quorum_common::DecryptRequest::default()
            }
        };
        let contract_details = match self.ptm.decrypt_payload(&payload) {
            Ok((d, _)) => d,
            Err(e) => {
                log::debug!("Extension: payload decrypt failed err={e}");
                Vec::new()
            }
        };
        if contract_details != address.0 {
            log::error!("Extension: wrong address in retrieved UUID");
            return false;
        }
        true
    }
}
