//! What the permission service needs from the node it runs in.
//!
//! In Go the service holds `*node.Node` and `*eth.Ethereum`. Here the node (`bin/geth`) implements
//! [`PermissionNode`] once and hands it to [`crate::PermissionCtrl::new`]. The same object can
//! serve `extension` (`NodeClient::backend`) and the BFT validator contract (`SelfClient`): the
//! RPC client part is a plain `quorum_accounts::abi::bind::ContractBackend`, see
//! [`PermissionNode::contract_backend`] for the exact behaviour required.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use quorum_accounts::abi::bind::ContractBackend;
use quorum_accounts::Manager;
use quorum_core::blockchain::BlockChain;
use quorum_crypto::PrivateKey;
use quorum_p2p::enode::Node;

use crate::config::PeerControl;

/// A stop signal (Go's `ptype.StopFeed`): once set, every wait of the service ends.
#[derive(Clone, Default)]
pub struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    pub fn new() -> Stop {
        Stop::default()
    }

    /// `StopFeed.Send(StopEvent{})`
    pub fn signal(&self) {
        *self.0 .0.lock().unwrap() = true;
        self.0 .1.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        *self.0 .0.lock().unwrap()
    }

    /// Waits for the signal for at most `d`; returns whether it was set.
    pub fn wait(&self, d: Duration) -> bool {
        let g = self.0 .0.lock().unwrap();
        if *g {
            return true;
        }
        let (g, _) = self.0 .1.wait_timeout(g, d).unwrap();
        *g
    }
}

/// The node as the permission service sees it. All methods may be called from any thread.
///
/// The methods that need a running Ethereum service (`blockchain`, `account_manager`,
/// `downloader_synchronising`, `contract_backend`) are only called after
/// [`PermissionNode::wait_ready`] returned `true`.
pub trait PermissionNode: PeerControl {
    /// `stack.DataDir()`: the directory of `permission-config.json`, `permissioned-nodes.json` and
    /// `disallowed-nodes.json`.
    fn data_dir(&self) -> PathBuf;

    /// `stack.GetNodeKey()`: the node key. The service signs its own transactions (the bootstrap of
    /// a new network: `setPolicy`, `init`, `addAdminNode`, `addAdminAccount`,
    /// `updateNetworkBootStatus`) with it.
    fn node_key(&self) -> PrivateKey;

    /// `stack.Server().Config.StaticNodes`: the nodes `static-nodes.json` lists, which become the
    /// initial node list of a new network.
    fn static_nodes(&self) -> Vec<Node>;

    /// Blocks until the Ethereum service is running and the in-process RPC server accepts calls
    /// (`node.Lifecycle(&ethereum)` and `rpc.InProcServerReadyEvent`). Returns `false` if `stop`
    /// is signalled first (or the Ethereum service will not run).
    fn wait_ready(&self, stop: &Stop) -> bool;

    /// `ethereum.BlockChain()`: the configuration (consensus engine, QIP714 block), the current
    /// block, and the chain head subscription.
    fn blockchain(&self) -> Arc<BlockChain>;

    /// `ethereum.AccountManager()`: the wallets that sign the transactions of the
    /// `quorumPermission_*` API.
    fn account_manager(&self) -> Arc<Manager>;

    /// `ethereum.Downloader().Synchronising()`
    fn downloader_synchronising(&self) -> bool;

    /// `ethclient.NewClient(stack.Attach())`: the client of the node's own RPC API that the
    /// permission contracts are called and transacted through. Required behaviour:
    ///
    /// * `pending_call_contract` / `pending_code_at` (`eth_call` and `eth_getCode` at `pending`)
    ///   run against the state with the node's pending transactions applied; the service reads
    ///   every contract this way (`CallOpts{Pending: true}`). A node without a pending block
    ///   (raft, or before the miner started) answers from the latest state.
    /// * `pending_nonce_at`, `suggest_gas_price`, `estimate_gas` and `send_transaction` as
    ///   `eth_getTransactionCount(pending)`, `eth_gasPrice`, `eth_estimateGas` and
    ///   `eth_sendRawTransaction`; the service only sends public transactions (no private
    ///   arguments), signed by the wallet or key it was given, with an explicit gas limit and gas
    ///   price (`0`), so the estimate is not used.
    /// * `subscribe_filter_logs` delivers the logs of blocks inserted after the call
    ///   (`eth_subscribe("logs")`); `from_block` is not used to replay history; the logs of a block
    ///   arrive in log index order and the blocks in chain order. `filter_logs` is not used.
    /// * `as_pending()` must return `Some`.
    ///
    /// Caller contract (which threads call into the returned backend, so what it must not do):
    /// the V2 model calls `transactionAllowed` synchronously from transaction pool validation
    /// (the pool lock is held), from the block import / miner apply path, and the node check runs
    /// in the p2p handshake task. The implementation must therefore not `block_on` the node's
    /// async runtime from these calls, and must not take the pool lock, the chain insert lock or
    /// any other lock those paths hold. Reads (`pending_call_contract`, `pending_code_at`) are
    /// served from the current state and must not wait for a block to be inserted.
    ///
    /// The same object serves the `extension` service (`quorum_extension::NodeClient::backend`).
    fn contract_backend(&self) -> Result<Arc<dyn ContractBackend>, String>;
}
