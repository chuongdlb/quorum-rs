//! Port of GoQuorum's `qlight` package: the support code of the Quorum light client (qlight)
//! and its server.
//!
//! * [`types`]: the private block data sent over the wire and the service interfaces;
//! * [`client_cache`]: the client's cache of private transaction data and private state roots;
//! * [`server`]: the server's resolver of the private data of a block and the auth provider;
//! * [`token_holder`]: the client's auth token holder;
//! * [`api`]: the `qlight` RPC namespace of the client;
//! * [`config`]: the TLS configuration of the qlight P2P transport and RPC client.
//!
//! Not ported (plugin system, out of scope per PORTING.md): the token manager plugin
//! (`client-security-plugin`, `ReloadPlugin`) of the token holder.

pub mod api;
pub mod client_cache;
pub mod config;
pub mod server;
pub mod token_holder;
pub mod types;

pub use api::PrivateQLightApi;
pub use client_cache::*;
pub use config::{new_tls_config, TlsConfig, TlsConfigs};
pub use server::*;
pub use token_holder::{current_token_of, RunningPeerAuthUpdater, TokenHolder};
pub use types::*;
