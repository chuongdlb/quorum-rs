//! Port of GoQuorum `extension/`: contract extension (share the state of a private contract with
//! a new party).
//!
//! # How it works
//!
//! The initiator deploys a *management contract* ([`contract`]) for the contract to extend, naming
//! the recipient (an admin account) and the recipient's PTM key. The existing parties vote on the
//! management contract (`doVote`); when all voted yes, the contract emits `CanPerformStateShare`,
//! and the node that created it sends the state of the contract to the recipient through the PTM
//! and stores the PTM hash in the management contract (`setSharedStateHash`), which emits
//! `StateShared`. The recipient's state processor sees that log and writes the state into its
//! private state ([`privacy_extension`]).
//!
//! # Wiring (for `bin/geth`)
//!
//! ```text
//! // the state processor hook (Go: DefaultServicesFactory + PopulateSetPrivateState)
//! let ext = Arc::new(ExtensionHandler::new(ptm.clone()));
//! ext.support_multitenancy(blockchain.supports_multitenancy());
//! ext.set_psmr(psmr.clone());                     // the PrivateStateMetadataResolver of the chain
//! blockchain.populate_set_private_state(Some(ext.set_private_state_hook()));
//!
//! // the service (Go: extension.New)
//! let svc = PrivacyService::new(ServiceConfig {
//!     ptm,                                        // Arc<dyn PrivateTransactionManager>
//!     connector,                                  // Arc<dyn NodeConnector>: node.AttachWithPSI(psi) + ethclient with PTM
//!     account_manager,                            // Arc<quorum_accounts::Manager>
//!     data_handler: Arc::new(JsonFileDataHandler::new(instance_dir)),
//!     state_fetcher: Arc::new(StateFetcher::new(blockchain.clone())),   // BlockChain implements ChainAccessor
//!     api_backend_helper,                         // Arc<dyn ApiBackendHelper> (the eth API backend)
//!     chain_config: blockchain.config().clone(),
//!     admin_checker,                              // Option<Arc<dyn AdminChecker>> (permission core), None: all admins
//! })?;
//! rpc_apis.push(svc.api());                       // namespace "quorumExtension", version "1.0", public
//! // once the eth service is up (the watchers subscribe to the node's logs):
//! svc.start()?;
//! // on shutdown:
//! svc.stop();
//! ```
//!
//! `NodeConnector::attach_with_psi` is the in-process RPC client of one private state
//! (`node.AttachWithPSI` plus `ethclient.NewClientWithPTM`): its [`NodeClient`] gives a
//! `quorum_accounts::abi::bind::ContractBackend` (calls on the pending state, private transaction
//! preparation and submission through the PTM, log subscriptions) and
//! `transaction_in_block` (for a privacy marker transaction the private transaction it carries).
//!
//! # Differences from Go (all deliberate)
//!
//! * A negative `balance` in a shared state is rejected (the share is dropped, the state
//!   reverted); Go accepts it and panics when the state is committed (RLP cannot encode it).
//! * **Unresolved divergence:** a `balance` of 2^256 or more is rejected here (the Rust state
//!   holds `U256`) while Go applies it (`big.Int`). No EVM execution can create such a balance;
//!   only a hand made PTM payload carries one. The test `known_divergence_balance_of_257_bits_or_more`
//!   pins both behaviours.
//! * Go dereferences nil in a few failure paths (no creation transaction found for a new
//!   extension log; no extra data for a contract that exists; no private state metadata found
//!   for a sender key); here these are ignored events or errors.
//! * `GetCode(address) != nil` of Go is "has code" here: Go also sees a contract whose code was
//!   just set to an empty, non-nil slice within the same block; the Rust state cannot tell
//!   nil from empty.
//! * A log subscription that ends stops its watcher (Go logs the error and keeps spinning on the
//!   closed error channel).
//! * `quorumExtension_*` error wording of the checks is Go's; errors of the layers below
//!   (bindings, PTM, wallets) carry the text of their Rust implementations.

pub mod api;
pub mod backend;
pub mod contract;
pub mod data_handler;
pub mod privacy_extension;
pub mod state_fetcher;
pub mod types;

pub use api::{AdminChecker, PrivateExtensionApi};
pub use backend::{ApiBackendHelper, NodeClient, NodeConnector, PrivacyService, ServiceConfig};
pub use data_handler::{DataHandler, JsonFileDataHandler, PsiContracts, EXTENSION_CONTRACT_DATA};
pub use privacy_extension::ExtensionHandler;
pub use state_fetcher::{ChainAccessor, StateFetcher};
pub use types::ExtensionContract;

#[cfg(test)]
mod tests;
