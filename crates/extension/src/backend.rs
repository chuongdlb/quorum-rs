//! `extension/backend.go`, `client.go`, `contract_facade.go`, `subscriptions.go`,
//! `extension_utilities.go`: the extension service. It watches the management contracts' events
//! on the node's own chain, keeps the list of extensions in progress, and takes the steps that
//! belong to this node (self vote of the initiator, sending the state when the vote is over).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use num_bigint::BigInt;
use quorum_accounts::abi::bind::{new_wallet_transactor, CallOpts, ContractBackend, TransactOpts};
use quorum_accounts::ethereum::FilterQuery;
use quorum_accounts::{Account, Manager};
use quorum_rpc::Context;
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_core::mps::PrivateStateMetadataResolver;
use quorum_ethapi::args::{PrivateTxArgs, SendTxArgs};
use quorum_ethapi::tx_api::ProxyClient;
use quorum_params::ChainConfig;
use quorum_private::engine::{ExtraMetadata, PRIVACY_FLAG_MANDATORY_RECIPIENTS, PRIVACY_FLAG_STANDARD_PRIVATE, PRIVACY_FLAG_STATE_VALIDATION};
use quorum_private::PrivateTransactionManager;
use quorum_types::{Log, PrivateStateIdentifier, Signer, Transaction};

use crate::api::{AdminChecker, ExtCtx, PrivateExtensionApi};
use crate::contract::{
    topic_hash, unpack_new_extension_created_log, ContractExtender, CAN_PERFORM_STATE_SHARE_TOPIC_HASH, EXTENSION_FINISHED_TOPIC_HASH,
    NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH,
};
use crate::data_handler::{DataHandler, PsiContracts};
use crate::state_fetcher::StateFetcher;
use crate::types::ExtensionContract;

/// default gas limit to use if not passed in sendTxArgs
pub const DEFAULT_GAS_LIMIT: u64 = 4712384;

/// Private participants must be specified for contract extension related transactions
pub const ERR_NOT_PRIVATE: &str = "must specify private participants";

/// `ethclient.Client` with PTM support, attached to the node through the RPC of one PSI
/// (`node.AttachWithPSI(psi)` + `ethclient.NewClientWithPTM(rpcClient, ptm)`).
pub trait NodeClient: Send + Sync {
    /// The calls, the pending state and the (private) transaction submission of the client, as
    /// the `bind` package uses them.
    fn backend(&self) -> Arc<dyn ContractBackend>;
    /// `Client.TransactionInBlock`: the transaction at an index of a block; for a privacy marker
    /// transaction the private transaction it carries (`GetPrivateTransaction`).
    fn transaction_in_block(&self, block_hash: &Hash, tx_index: u64) -> Result<Transaction, String>;
}

/// `node.AttachWithPSI`.
pub trait NodeConnector: Send + Sync {
    fn attach_with_psi(&self, psi: &PrivateStateIdentifier) -> Arc<dyn NodeClient>;
}

/// `APIBackendHelper` (the part of the eth API backend the extension uses).
pub trait ApiBackendHelper: Send + Sync {
    /// `PSMR()`
    fn psmr(&self) -> Arc<dyn PrivateStateMetadataResolver>;
    /// `SupportsMultitenancy(ctx)` is `token != nil && MultiTenantEnabled()`; this is the second half.
    fn multi_tenant_enabled(&self) -> bool;
    /// `IsPrivacyMarkerTransactionCreationEnabled()`
    fn is_privacy_marker_transaction_creation_enabled(&self) -> bool;
    /// `ethapi.ProxyAPISupport`: `Some` when the node is a QLight client that forwards the
    /// transaction signing calls to its server.
    fn proxy_client(&self) -> Option<Arc<dyn ProxyClient>> {
        None
    }
}

/// Everything `extension.New` is given.
pub struct ServiceConfig {
    pub ptm: Arc<dyn PrivateTransactionManager>,
    pub connector: Arc<dyn NodeConnector>,
    pub account_manager: Arc<Manager>,
    pub data_handler: Arc<dyn DataHandler>,
    pub state_fetcher: Arc<StateFetcher>,
    pub api_backend_helper: Arc<dyn ApiBackendHelper>,
    pub chain_config: Arc<ChainConfig>,
    /// `permission/core.CheckIfAdminAccount`; `None`: every account is an admin account
    /// (permissioned mode is not on).
    pub admin_checker: Option<Arc<dyn AdminChecker>>,
}

/// Go `PrivacyService`.
pub struct PrivacyService {
    pub(crate) ptm: Arc<dyn PrivateTransactionManager>,
    pub(crate) state_fetcher: Arc<StateFetcher>,
    pub(crate) account_manager: Arc<Manager>,
    pub(crate) data_handler: Arc<dyn DataHandler>,
    pub(crate) api_backend_helper: Arc<dyn ApiBackendHelper>,
    pub(crate) connector: Arc<dyn NodeConnector>,
    pub(crate) config: Arc<ChainConfig>,
    pub(crate) admin_checker: Option<Arc<dyn AdminChecker>>,
    /// `mu` and `psiContracts`
    pub(crate) psi_contracts: Mutex<PsiContracts>,
    stopped: AtomicBool,
    is_qlight_client: bool,
}

/// `common.Address.String()` of Go is the checksummed hex.
fn addr_hex(a: &Address) -> String {
    a.hex()
}

impl PrivacyService {
    /// `extension.New`: loads the extensions in progress. Registering the API and the lifecycle
    /// is up to the caller ([`PrivacyService::api`], [`PrivacyService::start`], [`PrivacyService::stop`]).
    pub fn new(cfg: ServiceConfig) -> Result<Arc<PrivacyService>, String> {
        let is_qlight_client = cfg.api_backend_helper.proxy_client().is_some();
        let psi_contracts = cfg.data_handler.load().map_err(|e| format!("could not load existing extension contracts: {e}"))?;
        Ok(Arc::new(PrivacyService {
            ptm: cfg.ptm,
            state_fetcher: cfg.state_fetcher,
            account_manager: cfg.account_manager,
            data_handler: cfg.data_handler,
            api_backend_helper: cfg.api_backend_helper,
            connector: cfg.connector,
            config: cfg.chain_config,
            admin_checker: cfg.admin_checker,
            psi_contracts: Mutex::new(psi_contracts),
            stopped: AtomicBool::new(false),
            is_qlight_client,
        }))
    }

    /// `apis()`: `{Namespace: "quorumExtension", Version: "1.0", Public: true}`.
    pub fn api(self: &Arc<Self>) -> quorum_rpc::Api {
        quorum_rpc::Api { namespace: "quorumExtension".to_string(), version: "1.0".to_string(), service: PrivateExtensionApi::new(self.clone()).service(), public: true }
    }

    pub(crate) fn new_node_client(&self, psi: &PrivateStateIdentifier) -> Arc<dyn NodeClient> {
        self.connector.attach_with_psi(psi)
    }

    pub(crate) fn management_contract(&self, psi: &PrivateStateIdentifier, address: Address) -> ContractExtender {
        ContractExtender::new(address, self.new_node_client(psi).backend())
    }

    pub(crate) fn backend(&self, psi: &PrivateStateIdentifier) -> Arc<dyn ContractBackend> {
        self.new_node_client(psi).backend()
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// `createSub`: runs `cb` for every log of the subscription until the service stops.
    fn create_sub(self: &Arc<Self>, psi: &PrivateStateIdentifier, query: FilterQuery, cb: Box<dyn Fn(Log) + Send + Sync>) -> Result<(), String> {
        let client = self.new_node_client(psi);
        let (sink, logs) = sync_channel::<Log>(128);
        let subscription = client.backend().subscribe_filter_logs(&Context::background(), &query, sink).map_err(|e| e.to_string())?;
        let me = self.clone();
        std::thread::Builder::new()
            .name("extension-watch".into())
            .spawn(move || {
                loop {
                    if me.is_stopped() {
                        break;
                    }
                    match logs.recv_timeout(Duration::from_millis(100)) {
                        Ok(l) => cb(l),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            log::error!("Contract extension watcher subscription error error=subscription closed");
                            break;
                        }
                    }
                }
                subscription.unsubscribe();
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Go `Start` (`node.Lifecycle`): the three watchers of every PSI.
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        log::debug!("extension service: starting");
        let _guard = self.psi_contracts.lock().unwrap();
        for psi in self.api_backend_helper.psmr().psis() {
            self.watch_for_new_contracts(&psi)?;
            self.watch_for_cancelled_contracts(&psi)?;
            self.watch_for_completion_events(&psi)?;
        }
        Ok(())
    }

    /// Go `Stop`.
    pub fn stop(&self) {
        log::info!("extension service: stopping");
        self.stopped.store(true, Ordering::SeqCst);
        log::info!("extension service: stopped");
    }

    fn query(topic: &str) -> FilterQuery {
        FilterQuery { topics: vec![vec![topic_hash(topic)]], ..Default::default() }
    }

    fn watch_for_new_contracts(self: &Arc<Self>, psi: &PrivateStateIdentifier) -> Result<(), String> {
        let me = self.clone();
        let psi_c = psi.clone();
        self.create_sub(psi, Self::query(NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH), Box::new(move |l| me.on_new_contract(&psi_c, l)))
    }

    fn watch_for_cancelled_contracts(self: &Arc<Self>, psi: &PrivateStateIdentifier) -> Result<(), String> {
        let me = self.clone();
        let psi_c = psi.clone();
        self.create_sub(psi, Self::query(EXTENSION_FINISHED_TOPIC_HASH), Box::new(move |l| me.on_extension_finished(&psi_c, l)))
    }

    fn watch_for_completion_events(self: &Arc<Self>, psi: &PrivateStateIdentifier) -> Result<(), String> {
        let me = self.clone();
        let psi_c = psi.clone();
        self.create_sub(psi, Self::query(CAN_PERFORM_STATE_SHARE_TOPIC_HASH), Box::new(move |l| me.on_can_perform_state_share(&psi_c, l)))
    }

    /// The callback of `watchForNewContracts`.
    pub fn on_new_contract(self: &Arc<Self>, psi: &PrivateStateIdentifier, found_log: Log) {
        let mut guard = self.psi_contracts.lock().unwrap();
        let client = self.new_node_client(psi);
        let tx = match client.transaction_in_block(&found_log.block_hash, found_log.tx_index) {
            Ok(tx) => tx,
            Err(e) => {
                // Go goes on with a nil transaction here and panics
                log::error!("Error fetching the extension creation transaction error={e}");
                return;
            }
        };
        let from = quorum_types::QuorumPrivateTxSigner.sender(&tx).unwrap_or_default();

        let new_extension_event = match unpack_new_extension_created_log(&found_log.data) {
            Ok(e) => e,
            Err(e) => {
                log::error!("Error unpacking extension creation log error={e}");
                return;
            }
        };

        let new_contract_extension = ExtensionContract {
            contract_extended: new_extension_event.to_extend,
            initiator: from,
            recipient: new_extension_event.recipient_address,
            recipient_ptm_key: new_extension_event.recipient_ptm_key,
            management_contract_address: found_log.address,
            creation_data: tx.data().to_vec(),
        };

        let enclave_key = quorum_common::bytes_to_encrypted_payload_hash(tx.data());
        let private_from = match self.ptm.receive(&enclave_key) {
            Ok((private_from, _, _, _)) => private_from,
            Err(e) => {
                log::error!("Error receiving private payload error={e}");
                return;
            }
        };

        guard.entry(psi.clone()).or_default().insert(found_log.address, new_contract_extension.clone());

        if let Err(e) = self.data_handler.save(&guard) {
            log::error!("Error writing extension data to file error={e}");
            return;
        }
        drop(guard);

        // if party is sender then complete self voting
        let is_sender = self.ptm.is_sender(&enclave_key).unwrap_or(false);

        if self.is_qlight_client {
            log::debug!("Extension: this is a light node and it does not handle self vote events address={}", addr_hex(&new_contract_extension.contract_extended));
            return;
        }

        if is_sender {
            let fetched_parties = match self.ptm.get_participants(&enclave_key) {
                Ok(p) if !p.is_empty() => p,
                Ok(_) => {
                    log::error!("Extension: unable to fetch all parties for extension management contract error=none");
                    return;
                }
                Err(e) => {
                    log::error!("Extension: unable to fetch all parties for extension management contract error={e}");
                    return;
                }
            };

            let psm = match self.api_backend_helper.psmr().resolve_for_managed_party(&private_from) {
                Ok(p) => p,
                Err(_) => return,
            };
            if psm.id != *psi {
                return;
            }

            let management = self.management_contract(psi, new_contract_extension.management_contract_address);
            let contract_creator = management.creator(&CallOpts::default()).unwrap_or_default();

            let tx_args = SendTxArgs {
                from: contract_creator,
                private: PrivateTxArgs { private_for: Some(fetched_parties), private_from, ..Default::default() },
                ..Default::default()
            };

            let api = PrivateExtensionApi::new(self.clone());
            let ctx = ExtCtx { psi: Some(psm.id.clone()), token: None };
            if let Err(e) = api.approve_extension(&ctx, new_contract_extension.management_contract_address, true, tx_args) {
                log::error!("Extension: initiator vote on management contract failed error={e}");
            }
        }
    }

    /// The callback of `watchForCancelledContracts`.
    pub fn on_extension_finished(&self, psi: &PrivateStateIdentifier, l: Log) {
        let mut guard = self.psi_contracts.lock().unwrap();
        let known = guard.get(psi).map_or(false, |m| m.contains_key(&l.address));
        if known {
            if let Some(m) = guard.get_mut(psi) {
                m.remove(&l.address);
            }
            if let Err(e) = self.data_handler.save(&guard) {
                log::error!("Failed to store list of contracts being extended error={e}");
            }
        }
    }

    /// The callback of `watchForCompletionEvents`: the vote is over and passed, so the creator of
    /// the management contract sends the state of the extended contract to the new party and
    /// records the PTM hash of it in the management contract.
    pub fn on_can_perform_state_share(self: &Arc<Self>, psi: &PrivateStateIdentifier, l: Log) {
        log::debug!("Extension: Received a completion event address={} blockNumber={}", addr_hex(&l.address), l.block_number);

        if self.is_qlight_client {
            log::debug!("Extension: this is a light node and it does not handle completion events address={}", addr_hex(&l.address));
            return;
        }

        let guard = self.psi_contracts.lock().unwrap();
        let extension_entry = match guard.get(psi).and_then(|m| m.get(&l.address)) {
            Some(e) => e.clone(),
            None => {
                // we didn't have this management contract, so ignore it
                log::debug!("Extension: this node doesn't participate in the contract extender address={}", addr_hex(&l.address));
                return;
            }
        };

        // Find the extension contract in order to interact with it
        let management = self.management_contract(psi, l.address);
        let contract_creator = match management.creator(&CallOpts::default()) {
            Ok(c) => c,
            Err(e) => {
                log::error!("[contract] caller.Creator error={e}");
                return;
            }
        };
        log::debug!("Extension: check if this node has the account that created the contract extender account={}", addr_hex(&contract_creator));
        if self.account_manager.find(&Account { address: contract_creator, ..Default::default() }).is_err() {
            log::warn!("Account used to sign extension contract no longer available account={}", addr_hex(&contract_creator));
            return;
        }

        // fetch all the participants and send
        let payload: EncryptedPayloadHash = quorum_common::bytes_to_encrypted_payload_hash(&extension_entry.creation_data);
        let fetched_parties = match self.ptm.get_participants(&payload) {
            Ok(p) if !p.is_empty() => p,
            other => {
                log::error!("Extension: Unable to fetch all parties for extension management contract error={:?}", other.err());
                return;
            }
        };
        log::debug!("Extension: able to fetch all parties parties={fetched_parties:?}");

        let private_from = match self.ptm.receive(&payload) {
            Ok((pf, _, _, _)) if !pf.is_empty() => pf,
            other => {
                log::error!("Extension: unable to fetch privateFrom(sender) for extension management contract error={:?}", other.err());
                return;
            }
        };
        log::debug!("Extension: able to fetch privateFrom(sender) privateFrom={private_from}");

        let tx_psi = match self.api_backend_helper.psmr().resolve_for_managed_party(&private_from) {
            Ok(p) => p,
            Err(e) => {
                log::error!("Extension: unable to resolve private state metadata for sender error={e}");
                return;
            }
        };
        if tx_psi.id != *psi {
            return;
        }
        let tx_args = SendTxArgs {
            from: contract_creator,
            private: PrivateTxArgs { private_for: Some(fetched_parties.clone()), private_from: private_from.clone(), ..Default::default() },
            ..Default::default()
        };
        let mut tx_opts = match self.generate_transact_options(&tx_args) {
            Ok(o) => o,
            Err(e) => {
                log::error!("service.accountManager.GenerateTransactOptions error={e} contractCreator={} privateFor={fetched_parties:?}", addr_hex(&contract_creator));
                return;
            }
        };

        // we found the account, so we can send
        let contract_to_extend = match management.contract_to_extend(&CallOpts::default()) {
            Ok(c) => c,
            Err(e) => {
                log::error!("[contract] caller.ContractToExtend error={e}");
                return;
            }
        };
        log::debug!("Extension: dump current state block={:?} contract={} psi={}", l.block_hash, addr_hex(&contract_to_extend), tx_psi.id);
        let entire_state_data = match self.state_fetcher.get_address_state_from_block(&l.block_hash, &contract_to_extend, &tx_psi.id) {
            Ok(d) => d,
            Err(e) => {
                log::error!("[state] service.stateFetcher.GetAddressStateFromBlock block={:?} contract={} error={e}", l.block_hash, addr_hex(&contract_to_extend));
                return;
            }
        };

        log::debug!("Extension: send the state dump to the new recipient recipients={fetched_parties:?}");

        // PSV & PP changes: send the new transaction with state dump to all participants
        let mut extra_meta_data = ExtraMetadata { privacy_flag: PRIVACY_FLAG_STANDARD_PRIVATE, ..Default::default() };
        match self.state_fetcher.get_privacy_meta_data(&l.block_hash, &contract_to_extend, &tx_psi.id) {
            Err(e) => log::error!("[privacyMetaData] fetch err err={e}"),
            Ok(privacy_meta_data) => {
                extra_meta_data.privacy_flag = privacy_meta_data.privacy_flag;
                if privacy_meta_data.privacy_flag == PRIVACY_FLAG_STATE_VALIDATION {
                    match self.state_fetcher.get_storage_root(&l.block_hash, &contract_to_extend, &tx_psi.id) {
                        Ok(storage_root) => extra_meta_data.ac_merkle_root = storage_root,
                        Err(e) => log::error!("[storageRoot] fetch err err={e}"),
                    }
                }
                // Fetch mandatory recipients data from Tessera - only when privacy flag is 2
                if privacy_meta_data.privacy_flag == PRIVACY_FLAG_MANDATORY_RECIPIENTS {
                    match self.ptm.get_mandatory(&privacy_meta_data.creation_tx_hash) {
                        Ok(m) if !m.is_empty() => {
                            log::debug!("Extension: able to fetch mandatory recipients mandatory={m:?}");
                            extra_meta_data.mandatory_recipients = m;
                        }
                        other => {
                            log::error!("Extension: Unable to fetch mandatory parties for extension management contract error={:?}", other.err());
                            return;
                        }
                    }
                }
            }
        }

        let hash_of_state_data = match self.ptm.send(&entire_state_data, &private_from, &fetched_parties, &extra_meta_data) {
            Ok((_, _, h)) => h,
            Err(e) => {
                log::error!("[ptm] service.ptm.Send stateDataInHex={} recipients={fetched_parties:?} error={e}", hex::encode(&entire_state_data));
                return;
            }
        };
        let hash_of_state_data_base64 = hash_of_state_data.to_base64();

        log::debug!("Extension: store the encrypted payload hash of dump state contract={}", addr_hex(&l.address));
        match management.set_shared_state_hash(&mut tx_opts, &hash_of_state_data_base64) {
            Err(e) => log::error!("[contract] transactor.SetSharedStateHash error={e} hashOfStateInBase64={hash_of_state_data_base64}"),
            Ok(tx) => log::debug!("Extension: transaction carrying shared state txhash={:?} private={}", tx.hash(), tx.is_private()),
        }
        drop(guard);
    }

    /// Go `GenerateTransactOptions`.
    pub fn generate_transact_options(&self, txa: &SendTxArgs) -> Result<TransactOpts, String> {
        let private_for = match &txa.private.private_for {
            Some(p) => p.clone(),
            None => return Err(ERR_NOT_PRIVATE.to_string()),
        };
        let from = Account { address: txa.from, ..Default::default() };
        // Find the account we plan to send the transaction from
        let wallet = self.account_manager.find(&from).map_err(|_| format!("no wallet found for account {}", addr_hex(&txa.from)))?;

        let mut tx_args = new_wallet_transactor(wallet, from, self.config.chain_id.map(|c| U256::from(c)));
        tx_args.private_from = txa.private.private_from.clone();
        tx_args.private_for = Some(private_for);
        tx_args.gas_limit = DEFAULT_GAS_LIMIT;
        tx_args.gas_price = Some(U256::ZERO);
        tx_args.is_using_privacy_precompile = self.api_backend_helper.is_privacy_marker_transaction_creation_enabled();

        if let Some(gp) = &txa.gas_price {
            tx_args.gas_price = Some(big_to_u256(&gp.0));
        }
        if let Some(g) = &txa.gas {
            tx_args.gas_limit = g.0;
        }
        Ok(tx_args)
    }

    /// Go `GetAllParticipants`: the participant list of a private contract (`None` for a
    /// standard private contract, which has no list).
    pub fn get_all_participants(&self, block_hash: &Hash, address: &Address, psi: &PrivateStateIdentifier) -> Result<Option<Vec<String>>, String> {
        let privacy_meta_data = self.state_fetcher.get_privacy_meta_data(block_hash, address, psi)?;
        if privacy_meta_data.privacy_flag.is_standard_private() {
            return Ok(None);
        }
        let participants = self.ptm.get_participants(&privacy_meta_data.creation_tx_hash).map_err(|e| e.to_string())?;
        Ok(Some(participants))
    }

    /// Go `CheckIfContractCreator`: this node created the contract.
    pub fn check_if_contract_creator(&self, block_hash: &Hash, address: &Address, psi: &PrivateStateIdentifier) -> bool {
        let privacy_meta_data = match self.state_fetcher.get_privacy_meta_data(block_hash, address, psi) {
            Ok(p) => p,
            Err(_) => return true,
        };
        match self.ptm.is_sender(&privacy_meta_data.creation_tx_hash) {
            Ok(true) => {}
            _ => return false,
        }
        let private_from = match self.ptm.receive(&privacy_meta_data.creation_tx_hash) {
            Ok((pf, _, _, _)) if !pf.is_empty() => pf,
            _ => return false,
        };
        match self.api_backend_helper.psmr().resolve_for_managed_party(&private_from) {
            Ok(psm) => psm.id == *psi,
            Err(_) => false,
        }
    }
}

fn big_to_u256(b: &BigInt) -> U256 {
    let (_, bytes) = b.to_bytes_be();
    U256::from_be_slice(&bytes[bytes.len().saturating_sub(32)..])
}

/// `generateUuid`: sends the address of the contract to the PTM, which encrypts it with a random
/// key and hashes it, so the hash is effectively random and a reference transaction exists
/// inside the PTM.
///
/// To ensure recoverability:
/// 1. the PTM encrypts the management contract address,
/// 2. the encrypted payload is sent to all participants of the extension,
/// 3. the received hash is the UUID.
pub fn generate_uuid(contract_address: &Address, private_from: &str, private_for: &[String], ptm: &dyn PrivateTransactionManager) -> Result<String, String> {
    let payload_hash = ptm.encrypt_payload(&contract_address.0, private_from, &[], &ExtraMetadata::default()).map_err(|e| e.to_string())?;
    let (_, _, hash) = ptm.send(&payload_hash, private_from, private_for, &ExtraMetadata::default()).map_err(|e| e.to_string())?;
    Ok(hash.hex())
}

/// `checkAddressInList`.
pub fn check_address_in_list(address_to_find: &Address, address_list: &[Address]) -> bool {
    address_list.contains(address_to_find)
}

