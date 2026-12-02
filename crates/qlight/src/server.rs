//! Port of `qlight/server.go`: the qlight server's resolver of the private data of a block and
//! the authorization of a client's token.

use crate::types::*;
use quorum_common::{bytes_to_encrypted_payload_hash, Hash};
use quorum_core::mps::PrivateStateManager;
use quorum_multitenancy::is_psi_authorized;
use quorum_private::engine::ExtraMetadata;
use quorum_private::{fetch_private_transaction_with_ptm, PrivateTransactionManager};
use quorum_rpc::security::AuthenticationManager;
use quorum_types::{Block, PrivateStateIdentifier};
use std::sync::{Arc, Mutex};

/// Go `privateBlockDataResolverImpl`.
pub struct PrivateBlockDataResolverImpl {
    private_state_manager: Arc<dyn PrivateStateManager>,
    ptm: Arc<dyn PrivateTransactionManager>,
}

/// Go `NewPrivateBlockDataResolver`.
pub fn new_private_block_data_resolver(private_state_manager: Arc<dyn PrivateStateManager>, ptm: Arc<dyn PrivateTransactionManager>) -> Arc<dyn PrivateBlockDataResolver> {
    Arc::new(PrivateBlockDataResolverImpl { private_state_manager, ptm })
}

impl PrivateBlockDataResolver for PrivateBlockDataResolverImpl {
    fn prepare_block_private_data(&self, block: &Block, psi: &str) -> Result<Option<BlockPrivateData>, String> {
        let psi_id = PrivateStateIdentifier(psi.to_string());
        let mut pvt_txs: Vec<PrivateTransactionData> = Vec::new();
        let psm = self.private_state_manager.resolve_for_user_context(Some(&psi_id))?;
        for tx in block.transactions() {
            let mut tx = tx.clone();
            if tx.is_privacy_marker() {
                if let Some(ptd) = self.fetch_private_data(tx.data(), &psm)? {
                    pvt_txs.push(ptd);
                }
                // an error to resolve the inner transaction is ignored, as in Go
                if let Ok(Some((inner, _, _))) = fetch_private_transaction_with_ptm(tx.data(), &*self.ptm) {
                    tx = Arc::new(inner);
                }
            }
            if tx.is_private() {
                if let Some(ptd) = self.fetch_private_data(tx.data(), &psm)? {
                    pvt_txs.push(ptd);
                }
            }
        }
        if pvt_txs.is_empty() {
            return Ok(None);
        }
        let mut private_state_root = Hash::default();
        match self.private_state_manager.state_repository(&block.root()) {
            Err(e) => quorum_log::debug!("Unable to retrieve private state repo while preparing the private block data", "block.No" => block.number_u64(), "psi" => psi.to_string(), "err" => e),
            Ok(repo) => match repo.private_state_root(&psi_id) {
                Ok(r) => private_state_root = r,
                Err(e) => quorum_log::debug!("Unable to retrieve private state root while preparing the private block data", "block.No" => block.number_u64(), "psi" => psi.to_string(), "err" => e),
            },
        }
        Ok(Some(BlockPrivateData { block_hash: block.hash(), psi: psi_id, private_state_root, private_transactions: pvt_txs }))
    }
}

impl PrivateBlockDataResolverImpl {
    /// Go `fetchPrivateData`.
    fn fetch_private_data(&self, encrypted_payload_hash: &[u8], psm: &quorum_core::mps::PrivateStateMetadata) -> Result<Option<PrivateTransactionData>, String> {
        let tx_hash = bytes_to_encrypted_payload_hash(encrypted_payload_hash);
        let (_, _, private_tx, extra) = self.ptm.receive(&tx_hash).map_err(|e| e.to_string())?;
        // we're not party to this transaction
        let Some(private_tx) = private_tx else { return Ok(None) };
        let mut extra: ExtraMetadata = extra.unwrap_or_default();
        if self.private_state_manager.not_include_any(psm, &extra.managed_parties) {
            return Ok(None);
        }
        extra.managed_parties = psm.filter_addresses(&extra.managed_parties);
        let is_sender = if psm.addresses.is_empty() {
            // this is not an MPS node so we have to ask tessera
            self.ptm.is_sender(&tx_hash).map_err(|e| e.to_string())?
        } else {
            // this is an MPS node so we can speed up the IsSender logic by checking the addresses
            // in the private state metadata
            !psm.not_include_any(std::slice::from_ref(&extra.sender))
        };
        Ok(Some(PrivateTransactionData { hash: Some(tx_hash), payload: private_tx, extra: Some(extra), is_sender }))
    }
}

/// Go `authProviderImpl`.
pub struct AuthProviderImpl {
    private_state_manager: Arc<dyn PrivateStateManager>,
    auth_manager_provider: Option<AuthManagerProvider>,
    state: Mutex<(Option<Arc<dyn AuthenticationManager>>, bool)>,
}

/// Go `NewAuthProvider`.
pub fn new_auth_provider(private_state_manager: Arc<dyn PrivateStateManager>, auth_manager_provider: Option<AuthManagerProvider>) -> Arc<AuthProviderImpl> {
    Arc::new(AuthProviderImpl { private_state_manager, auth_manager_provider, state: Mutex::new((None, false)) })
}

#[async_trait::async_trait]
impl AuthProvider for AuthProviderImpl {
    async fn initialize(&self) -> Result<(), String> {
        if let Some(provider) = &self.auth_manager_provider {
            let manager = provider();
            self.state.lock().unwrap().0 = manager.clone();
            let Some(manager) = manager else { return Ok(()) };
            let enabled = manager.is_enabled().await.map_err(|e| e.to_string())?;
            self.state.lock().unwrap().1 = enabled;
        }
        Ok(())
    }

    async fn authorize(&self, token: &str, psi: &str) -> Result<(), String> {
        let (manager, enabled) = {
            let g = self.state.lock().unwrap();
            (g.0.clone(), g.1)
        };
        if !enabled {
            return Ok(());
        }
        let manager = manager.ok_or_else(|| "no authentication manager".to_string())?;
        let auth_token = manager.authenticate(token).await.map_err(|e| e.to_string())?;
        let psi_id = PrivateStateIdentifier(psi.to_string());
        // check that we have access to the relevant PSI
        if !is_psi_authorized(&auth_token, &psi_id)? {
            return Err("PSI not authorized".to_string());
        }
        // check that we have access to qlight://p2p , rpc://eth_*
        let (mut qlight_p2p, mut rpc_eth) = (false, false);
        for ga in &auth_token.authorities {
            if ga.raw == "p2p://qlight" {
                qlight_p2p = true;
            }
            if ga.raw == "rpc://eth_*" {
                rpc_eth = true;
            }
        }
        if !qlight_p2p || !rpc_eth {
            return Err(format!("The P2P token does not have the necessary authorization p2p={qlight_p2p} rpcETH={rpc_eth}"));
        }
        // try to resolve the PSI
        self.private_state_manager.resolve_for_user_context(Some(&psi_id)).map_err(|e| format!("QLight auth error: {e}"))?;
        Ok(())
    }
}
