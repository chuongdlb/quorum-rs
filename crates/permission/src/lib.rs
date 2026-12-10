//! Port of GoQuorum `permission/`: smart contract based permissioning (the `v1` model and the
//! `v2` model aligned with the EEA specification), the caches the enforcement reads, the
//! enforcement points, and the `quorumPermission_*` RPC API.
//!
//! # Wiring (`bin/geth`)
//!
//! ```ignore
//! // cmd/utils/flags.go RegisterPermissionService: only when --permissioned is set and the
//! // node is not started with the legacy file based permissioning
//! let cfg = quorum_permission::config::parse_permission_config(&data_dir)?;   // permission-config.json
//! let core = Arc::new(PermissionCore::new());
//! let ctrl = PermissionCtrl::new(node, core.clone(), cfg, use_dns, Some(chain_id))?;
//! rpc_apis.push(("quorumPermission", "1.0", true, QuorumControlsApi::new(ctrl.clone()).service()));
//! // enforcement points of the rest of the node
//! hooks::install_core_hooks(&core);                       // core.IsV2Permission / CheckAccountPermission
//! server.set_is_node_permissioned(ctrl.node_permissioned_fn());  // p2p handshake (main.go)
//! downloader / chain syncer / raft snapshot: `core.set_sync_status()` when a sync starts or is not needed
//! eth API `send_tx`: `core.validate_node_for_txn(&node_id, &tx.from())` (api_backend.go SendTx)
//! // life cycle
//! ctrl.start();            // Lifecycle.Start: waits for the eth service on a thread
//! ctrl.after_start()?;     // after the node started its services (eth, rpc): populates the caches,
//!                          // installs the transaction check, starts the watchers
//! ctrl.stop();             // Lifecycle.Stop
//! ```
//!
//! The node implements [`PermissionNode`] (and `config::PeerControl`); its `contract_backend` is
//! the client of the node's own RPC API (`SelfClient`): see the trait for the exact behaviour.
//! `PermissionCore` implements `quorum_extension::AdminChecker` for the extension service.
//!
//! # Differences from Go
//!
//! * The contract bindings are hand written calls (`contracts`): the ABI JSON and the deployment
//!   bytecode are data (`data/v1`, `data/v2`, written out by the Go `abigen` constants).
//! * The package level state of `permission/core` (the caches, the defaults and the flags) is a
//!   [`core::PermissionCore`] value. One value is installed per process by `bin/geth`.
//! * Go's nil dereferences that make an RPC method answer "method handler crashed" are that error
//!   here; the ones that would kill the process (a panic in a goroutine) are errors or `false`.
//! * One log subscription per contract (the events are handled in the order of the chain) where Go
//!   subscribes each event on a channel of its own and `select`s among them.


pub mod api;
pub mod config;
pub mod contracts;
pub mod core;
pub mod ctrl;
pub mod gojson;
pub mod hooks;
pub mod lru;
pub mod node;
pub mod services;
pub mod watch;

pub use ctrl::PermissionCtrl;
pub use node::{PermissionNode, Stop};

#[cfg(test)]
mod tests;
