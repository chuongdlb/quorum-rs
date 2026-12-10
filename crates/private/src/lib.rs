//! Port of GoQuorum `private/`: the `PrivateTransactionManager` interface, the global `P`
//! selected through the `PRIVATE_CONFIG` environment variable, and the Tessera, Constellation,
//! QLight caching proxy and "not in use" implementations.

pub mod cache;
pub mod constellation;
pub mod engine;
pub mod http;
pub mod json;
pub mod notinuse;
pub mod qlightptm;
pub mod tessera;
pub mod testutil;

use engine::*;
use quorum_common::http::{self as cfgmod, Config};
use quorum_common::{DecryptRequest, EncryptedPayloadHash};
use quorum_types::Transaction;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

/// Go `Identifiable`.
pub trait Identifiable {
    fn name(&self) -> String;
    fn has_feature(&self, f: Feature) -> bool;
}

/// Go `PrivateTransactionManager`. Optional byte slices and metadata are `Option` (Go `nil`).
pub trait PrivateTransactionManager: Send + Sync {
    fn name(&self) -> String;
    fn has_feature(&self, f: Feature) -> bool;

    fn send(&self, data: &[u8], from: &str, to: &[String], extra: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError>;
    fn store_raw(&self, data: &[u8], from: &str) -> Result<EncryptedPayloadHash, PtmError>;
    fn send_signed_tx(&self, data: &EncryptedPayloadHash, to: &[String], extra: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError>;
    #[allow(clippy::type_complexity)]
    fn receive(&self, data: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError>;
    #[allow(clippy::type_complexity)]
    fn receive_raw(&self, data: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError>;
    fn is_sender(&self, tx_hash: &EncryptedPayloadHash) -> Result<bool, PtmError>;
    fn get_participants(&self, tx_hash: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError>;
    fn get_mandatory(&self, tx_hash: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError>;
    fn encrypt_payload(&self, data: &[u8], from: &str, to: &[String], extra: &ExtraMetadata) -> Result<Vec<u8>, PtmError>;
    fn decrypt_payload(&self, payload: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError>;
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError>;

    /// `tessera.Is(ptm)`
    fn is_tessera(&self) -> bool {
        false
    }
    /// `constellation.Is(ptm)`
    fn is_constellation(&self) -> bool {
        false
    }
    /// `qlightptm.Is(ptm)`
    fn is_qlight(&self) -> bool {
        false
    }
    /// Go `ptm.(HasRPCClient)`: the caching proxy takes the RPC client of the node.
    fn as_has_rpc_client(&self) -> Option<&dyn HasRpcClient> {
        None
    }
}

/// Go `RPCClientCaller` (`Call(result, method, args...)`): the result is returned decoded as JSON.
pub trait RpcClientCaller: Send + Sync {
    fn call(&self, method: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value, String>;
}

/// Go `HasRPCClient`.
pub trait HasRpcClient {
    fn set_rpc_client(&self, client: Arc<dyn RpcClientCaller>);
}

static P: RwLock<Option<Arc<dyn PrivateTransactionManager>>> = RwLock::new(None);
static IS_PRIVACY_ENABLED: AtomicBool = AtomicBool::new(false);

/// Go global `private.P`.
pub fn p() -> Option<Arc<dyn PrivateTransactionManager>> {
    P.read().unwrap().clone()
}

/// Assigns `private.P`.
///
/// In Go the privacy marker precompile (`core/vm`) reads `private.P` directly. Here the VM has no
/// dependency on this crate and reaches the PTM through a hook, so setting the process's PTM
/// installs that hook as well: one call does both and the hook cannot be forgotten (without it
/// every privacy marker transaction would be skipped silently).
pub fn set_p(ptm: Option<Arc<dyn PrivateTransactionManager>>) {
    *P.write().unwrap() = ptm;
    install_vm_fetcher();
}

/// Go `GetLegacyEnvironmentConfig`.
pub fn get_legacy_environment_config() -> Result<Config, String> {
    from_environment_or_nil("PRIVATE_CONFIG")
}

/// Go `FromEnvironmentOrNil`.
pub fn from_environment_or_nil(name: &str) -> Result<Config, String> {
    let cfg_path = std::env::var(name).unwrap_or_default();
    cfgmod::fetch_config_or_ignore(&cfg_path)
}

/// Go `InitialiseConnection`.
pub fn initialise_connection(cfg: &Config, is_light_client: bool) -> Result<(), String> {
    // Go assigns `P, err = ...`: a failure leaves P nil
    let res = if is_light_client { new_qlight_tx_manager() } else { new_private_tx_manager(cfg) };
    match res {
        Ok(ptm) => {
            set_p(Some(ptm));
            Ok(())
        }
        Err(e) => {
            set_p(None);
            Err(e)
        }
    }
}

/// Go `IsQuorumPrivacyEnabled`.
pub fn is_quorum_privacy_enabled() -> bool {
    IS_PRIVACY_ENABLED.load(Ordering::SeqCst)
}

static QLIGHT_PTM: RwLock<Option<Arc<qlightptm::CachingProxyTxManager>>> = RwLock::new(None);

/// The caching proxy that `NewQLightTxManager` installed as `private.P` (Go: `private.P.(*qlightptm.CachingProxyTxManager)`
/// in `NewClientCache`).
pub fn qlight_caching_proxy() -> Option<Arc<qlightptm::CachingProxyTxManager>> {
    QLIGHT_PTM.read().unwrap().clone()
}

/// Go `NewQLightTxManager`.
pub fn new_qlight_tx_manager() -> Result<Arc<dyn PrivateTransactionManager>, String> {
    IS_PRIVACY_ENABLED.store(true, Ordering::SeqCst);
    let ptm = Arc::new(qlightptm::CachingProxyTxManager::new());
    *QLIGHT_PTM.write().unwrap() = Some(ptm.clone());
    Ok(ptm)
}

/// Go `NewPrivateTxManager`.
pub fn new_private_tx_manager(cfg: &Config) -> Result<Arc<dyn PrivateTransactionManager>, String> {
    if cfg.connection_type == cfgmod::NO_CONNECTION {
        log::info!("Running with private transaction manager disabled - quorum private transactions will not be supported");
        return Ok(Arc::new(notinuse::PrivateTransactionManager));
    }
    let client = http::create_client(cfg).map_err(|e| format!("unable to create connection to private tx manager due to: {}", e))?;
    let ptm = select_private_tx_manager(client).map_err(|e| format!("unable to connect to private tx manager due to: {}", e))?;
    IS_PRIVACY_ENABLED.store(true, Ordering::SeqCst);
    Ok(ptm)
}

fn select_private_tx_manager(client: http::Client) -> Result<Arc<dyn PrivateTransactionManager>, String> {
    let res = client.get("/upcheck")?;
    if res.status != 200 {
        return Err(err_private_tx_manager_not_ready().0);
    }
    let res = client.get("/version")?;
    let version = String::from_utf8_lossy(&res.body).into_owned();
    let ptm: Arc<dyn PrivateTransactionManager> = if res.status != 200 {
        Arc::new(constellation::new(client))
    } else {
        let api_version = tessera::retrieve_tessera_api_version(&client);
        Arc::new(tessera::new(client, api_version.as_bytes()))
    };
    log::info!("Target Private Tx Manager name={} distributionVersion={}", ptm.name(), version);
    Ok(ptm)
}

/// Go `FetchPrivateTransaction`.
#[allow(clippy::type_complexity)]
pub fn fetch_private_transaction(data: &[u8]) -> Result<Option<(Transaction, Vec<String>, ExtraMetadata)>, String> {
    let ptm = p().ok_or_else(|| "private transaction manager not available".to_string())?;
    fetch_private_transaction_with_ptm(data, ptm.as_ref())
}

/// Go `FetchPrivateTransactionWithPTM`.
#[allow(clippy::type_complexity)]
pub fn fetch_private_transaction_with_ptm(data: &[u8], ptm: &dyn PrivateTransactionManager) -> Result<Option<(Transaction, Vec<String>, ExtraMetadata)>, String> {
    let tx_hash = quorum_common::bytes_to_encrypted_payload_hash(data);
    let (_, managed_parties, tx_data, metadata) = ptm.receive(&tx_hash).map_err(|e| e.0)?;
    let tx_data = match tx_data {
        Some(d) => d,
        None => return Ok(None),
    };
    let v = json::decode_first(&tx_data).map_err(|e| {
        log::trace!("failed to deserialize private transaction err={}", e);
        e
    })?;
    let tx: Transaction = serde_json::from_value(v).map_err(|e| e.to_string())?;
    Ok(Some((tx, managed_parties, metadata.unwrap_or_default())))
}

/// The hook `core/vm` uses to reach `private.P`: installs [`fetch_private_transaction`] as the
/// private transaction fetcher of the privacy marker precompile.
struct VmFetcher;

impl quorum_vm::contracts_quorum::PrivateTransactionFetcher for VmFetcher {
    fn fetch_private_transaction(&self, data: &[u8]) -> Result<Option<Transaction>, String> {
        // the precompile (`core/vm/contracts_quorum.go`) logs a failure at error level, once
        fetch_private_transaction(data).map(|r| r.map(|(tx, _, _)| tx))
    }
}

/// Registers the PTM client with the VM. [`set_p`] (and so [`initialise_connection`]) already
/// does this; the function stays public and idempotent.
pub fn install_vm_fetcher() {
    quorum_vm::contracts_quorum::set_private_transaction_fetcher(Some(Box::new(VmFetcher)));
}
