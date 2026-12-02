//! Go `utils.RegisterPermissionService` and the permission part of `startNode`
//! (`cmd/geth/main.go`): the smart contract based permissioning service, the connection check of
//! the p2p server and the enforcement points of the rest of the node.
//!
//! Go keeps the state of `permission/core` in package variables; here it is one
//! [`PermissionCore`] per process ([`core`]), which the enforcement points read: the transaction
//! pool and the state processor (`quorum_permission::hooks`), `SendTx` of the API backend, the
//! downloader and the raft handler (`SetSyncStatus`), the p2p server and the extension service.

use std::any::Any;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use quorum_accounts::abi::bind::ContractBackend;
use quorum_accounts::Manager;
use quorum_common::U256;
use quorum_core::blockchain::BlockChain;
use quorum_crypto::PrivateKey;
use quorum_node::event::InProcServerReadyEvent;
use quorum_node::node::{Lifecycle, Node};
use quorum_node::Error as NodeError;
use quorum_p2p::enode::Node as EnodeNode;
use quorum_permission::api::QuorumControlsApi;
use quorum_permission::config::{parse_permission_config, PeerControl};
use quorum_permission::core::PermissionCore;
use quorum_permission::{hooks, PermissionCtrl, PermissionNode, Stop};

use crate::ethereum::Ethereum;
use crate::node_backend::{NodeBackend, NodeClientShared};

static CORE: OnceLock<Arc<PermissionCore>> = OnceLock::new();

/// The state of `permission/core` of this process.
pub fn core() -> Arc<PermissionCore> {
    CORE.get_or_init(|| Arc::new(PermissionCore::new())).clone()
}

/// The node as the permission service sees it.
struct PermNode {
    node: Arc<Node>,
    eth: Arc<Ethereum>,
    shared: Arc<NodeClientShared>,
    /// `stack.EventMux().Subscribe(rpc.InProcServerReadyEvent{})`, taken when the service is created
    ready: Mutex<Receiver<Arc<dyn Any + Send + Sync>>>,
}

impl PeerControl for PermNode {
    fn has_p2p_server(&self) -> bool {
        true
    }

    fn remove_peer(&self, node: &EnodeNode) {
        // Go `Server().RemovePeer` hands the removal to the server's loop and returns
        let server = self.node.server();
        let node = node.clone();
        self.node.runtime_handle().spawn(async move { server.remove_peer(&node).await });
    }

    fn remove_raft_peer(&self, enode_url: &str) -> Option<Result<(), String>> {
        // `node.Lifecycle(&raftService)` fails: nothing is done
        let svc = self.node.lifecycle::<quorum_raft::service::RaftService>().ok()?;
        let api = quorum_raft::api::PublicRaftApi::new(svc.protocol_manager().clone());
        Some(api.get_raft_id(enode_url).and_then(|id| api.remove_peer(id)).map_err(|e| e.to_string()))
    }
}

impl PermissionNode for PermNode {
    fn data_dir(&self) -> PathBuf {
        PathBuf::from(self.node.data_dir())
    }

    fn node_key(&self) -> PrivateKey {
        self.node.get_node_key()
    }

    fn static_nodes(&self) -> Vec<EnodeNode> {
        self.node.config().static_nodes()
    }

    fn wait_ready(&self, stop: &Stop) -> bool {
        let rx = self.ready.lock().unwrap();
        loop {
            if stop.is_stopped() {
                return false;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(_) => return true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn blockchain(&self) -> Arc<BlockChain> {
        self.eth.blockchain.clone()
    }

    fn account_manager(&self) -> Arc<Manager> {
        self.node.account_manager_arc()
    }

    fn downloader_synchronising(&self) -> bool {
        self.eth.handler.as_ref().map_or(false, |h| h.downloader.synchronising())
    }

    fn contract_backend(&self) -> Result<Arc<dyn ContractBackend>, String> {
        Ok(Arc::new(NodeBackend::new(self.shared.clone(), None)))
    }
}

/// `node.Lifecycle` of the service.
struct PermissionLifecycle(Arc<PermissionCtrl>);

impl Lifecycle for PermissionLifecycle {
    fn start(&self) -> Result<(), NodeError> {
        self.0.start();
        Ok(())
    }

    fn stop(&self) -> Result<(), NodeError> {
        self.0.stop();
        Ok(())
    }

    fn type_name(&self) -> String {
        "*permission.PermissionCtrl".to_string()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// Go `RegisterPermissionService(stack, useDns, chainID)`: reads `permission-config.json` from the
/// data directory, creates the service and registers its API and life cycle.
pub fn register_permission_service(node: &Arc<Node>, eth: &Arc<Ethereum>, use_dns: bool, chain_id: Option<U256>) -> Result<Arc<PermissionCtrl>, String> {
    let config = parse_permission_config(std::path::Path::new(&node.data_dir())).map_err(|e| format!("loading of permission-config.json failed due to {e}"))?;
    let core = core();
    let pn = Arc::new(PermNode {
        node: node.clone(),
        eth: eth.clone(),
        shared: NodeClientShared::new(eth.backend.clone()),
        ready: Mutex::new(node.event_mux().subscribe::<InProcServerReadyEvent>()),
    });
    let ctrl = PermissionCtrl::new(pn, core.clone(), config, use_dns, chain_id).map_err(|e| format!("failed to load the permission contracts as given in permission-config.json due to {e}"))?;
    node.register_apis(vec![quorum_rpc::Api { namespace: "quorumPermission".to_string(), version: "1.0".to_string(), service: QuorumControlsApi::new(ctrl.clone()).service(), public: true }]);
    node.register_lifecycle(Arc::new(PermissionLifecycle(ctrl.clone())));
    // `core.IsV2Permission` and `core.CheckAccountPermission` of the transaction pool and the state processor
    hooks::install_core_hooks(&core);
    log::info!("permission service registered");
    Ok(ctrl)
}

/// The permission part of `startNode`: `if stack.Config().EnableNodePermission { ... }`.
pub fn after_node_start(node: &Arc<Node>, ctrl: Option<&Arc<PermissionCtrl>>) -> Result<(), String> {
    if !node.config().enable_node_permission {
        return Ok(());
    }
    // `stack.Server().SetIsNodePermissioned(permission.IsNodePermissioned)`
    match ctrl {
        Some(c) => node.server().set_is_node_permissioned(c.node_permissioned_fn()),
        None => {
            let core = core();
            node.server().set_is_node_permissioned(Arc::new(move |n, nodename, current, datadir, direction| {
                quorum_permission::ctrl::is_node_permissioned(&core, None, n, nodename, current, datadir, direction)
            }));
        }
    }
    if node.is_permission_enabled() {
        let ctrl = ctrl.ok_or_else(|| "Permission service not runnning: unknown service".to_string())?;
        ctrl.after_start().map_err(|e| format!("Permission service post construct failure: {e}"))?;
    }
    Ok(())
}
