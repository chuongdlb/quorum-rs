//! Go `utils.RegisterExtensionService` and `extension.NewServicesFactory`: the contract
//! extension service, registered when the private transaction manager is in use.

use std::any::Any;
use std::sync::Arc;

use quorum_accounts::abi::bind::ContractBackend;
use quorum_core::mps::PrivateStateMetadataResolver;
use quorum_extension::api::AdminChecker;
use quorum_extension::backend::{ApiBackendHelper, NodeClient, NodeConnector, PrivacyService, ServiceConfig};
use quorum_extension::data_handler::JsonFileDataHandler;
use quorum_extension::privacy_extension::ExtensionHandler;
use quorum_extension::state_fetcher::StateFetcher;
use quorum_node::node::{Lifecycle, Node};
use quorum_node::Error as NodeError;
use quorum_types::{PrivateStateIdentifier, Transaction};

use crate::ethereum::Ethereum;
use crate::node_backend::{NodeBackend, NodeClientShared};

/// `node.AttachWithPSI(psi)` + `ethclient.NewClientWithPTM(rpcClient, ptm)`.
struct PsiClient {
    backend: Arc<NodeBackend>,
}

impl NodeClient for PsiClient {
    fn backend(&self) -> Arc<dyn ContractBackend> {
        self.backend.clone()
    }

    fn transaction_in_block(&self, block_hash: &quorum_common::Hash, tx_index: u64) -> Result<Transaction, String> {
        self.backend.transaction_in_block(block_hash, tx_index)
    }
}

struct Connector {
    shared: Arc<NodeClientShared>,
}

impl NodeConnector for Connector {
    fn attach_with_psi(&self, psi: &PrivateStateIdentifier) -> Arc<dyn NodeClient> {
        Arc::new(PsiClient { backend: Arc::new(NodeBackend::new(self.shared.clone(), Some(psi.clone()))) })
    }
}

/// The part of `ethService.APIBackend` the extension service uses.
struct BackendHelper {
    eth: Arc<Ethereum>,
}

impl ApiBackendHelper for BackendHelper {
    fn psmr(&self) -> Arc<dyn PrivateStateMetadataResolver> {
        quorum_ethapi::backend::Backend::psmr(&*self.eth.backend)
    }

    fn multi_tenant_enabled(&self) -> bool {
        self.eth.config.multitenancy
    }

    fn is_privacy_marker_transaction_creation_enabled(&self) -> bool {
        quorum_ethapi::backend::Backend::is_privacy_marker_transaction_creation_enabled(&*self.eth.backend)
    }
}

/// `node.Lifecycle` of the service.
struct ExtensionLifecycle(Arc<PrivacyService>);

impl Lifecycle for ExtensionLifecycle {
    fn start(&self) -> Result<(), NodeError> {
        self.0.start().map_err(NodeError::Other)
    }

    fn stop(&self) -> Result<(), NodeError> {
        self.0.stop();
        Ok(())
    }

    fn type_name(&self) -> String {
        "*extension.PrivacyService".to_string()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// Go `RegisterExtensionService`: `extension.NewServicesFactory(stack, private.P, ethService)`.
/// `admin_checker` is `permission/core.CheckIfAdminAccount` (`None` when the node is not permissioned).
pub fn register_extension_service(node: &Arc<Node>, eth: &Arc<Ethereum>, admin_checker: Option<Arc<dyn AdminChecker>>) -> Result<(), String> {
    let ptm = quorum_private::p().ok_or_else(|| "the private transaction manager is not available".to_string())?;
    let data_handler = Arc::new(JsonFileDataHandler::new(node.instance_dir()));
    let state_fetcher = Arc::new(StateFetcher::new(eth.blockchain.clone()));
    let service = PrivacyService::new(ServiceConfig {
        ptm: ptm.clone(),
        connector: Arc::new(Connector { shared: NodeClientShared::new(eth.backend.clone()) }),
        account_manager: node.account_manager_arc(),
        data_handler,
        state_fetcher,
        api_backend_helper: Arc::new(BackendHelper { eth: eth.clone() }),
        chain_config: eth.blockchain.config().clone(),
        admin_checker,
    })?;
    // Register service to node
    node.register_apis(vec![service.api()]);
    node.register_lifecycle(Arc::new(ExtensionLifecycle(service)));

    let handler = Arc::new(ExtensionHandler::new(ptm));
    handler.support_multitenancy(eth.blockchain.supports_multitenancy());
    handler.set_psmr(eth.blockchain.private_state_manager());
    eth.blockchain.populate_set_private_state(Some(handler.set_private_state_hook()));
    log::info!("extension service registered");
    Ok(())
}
