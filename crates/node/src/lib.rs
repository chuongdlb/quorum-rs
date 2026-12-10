//! Port of GoQuorum `node/`: the service container that wires configuration, the account
//! manager, the p2p server, the RPC endpoints and the registered lifecycles.

pub mod api;
pub mod config;
pub mod defaults;
pub mod errors;
pub mod event;
pub mod flock;
pub mod node;
pub mod plugin;

pub use config::{default_http_endpoint, default_ipc_endpoint, default_ws_endpoint, make_account_manager, Config};
pub use defaults::{default_config, default_data_dir};
pub use errors::{Error, StopError};
pub use node::{Lifecycle, Node};
