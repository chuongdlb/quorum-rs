//! Port of GoQuorum `rpc/`: a JSON-RPC 2.0 server and client over HTTP, WebSocket, unix
//! domain sockets (IPC), stdio and in-process pipes, with the Quorum security and
//! multitenancy additions. The HTTP/WebSocket stack of `node/rpcstack.go` that belongs to
//! the RPC layer lives in [`stack`].

pub mod args;
pub mod client;
pub mod codec;
pub mod context;
pub mod error;
pub mod handler;
pub mod http;
pub mod ipc;
pub mod json;
pub mod scanner;
pub mod security;
pub mod server;
pub mod service;
pub mod stack;
pub mod subscription;
pub mod types;
pub mod websocket;

pub use args::RpcArg;
pub use client::{dial, dial_context, BatchElem, Client};
pub use codec::{Codec, StreamCodec};
pub use context::{CallContext, Context, HttpMeta};
pub use error::{ContextError, Error, HttpError, JsonError};
pub use json::{go_float, GoFloat32, GoFloat64, GoRawMessage};
pub use http::{dial_http, dial_http_with_client, HttpClient, HttpTimeouts, DEFAULT_HTTP_TIMEOUTS};
pub use ipc::{dial_io, dial_ipc, dial_stdio};
pub use security::{HttpCredentialsProviderFunc, PsiProviderFunc};
pub use server::{start_ipc_endpoint, Server, METADATA_API};
pub use service::{Service, ServiceRegistry};
pub use subscription::{ClientSubscription, Notifier, Subscription};
pub use types::{Api, BlockNumber, BlockNumberOrHash};
pub use websocket::{dial_websocket, dial_websocket_with_custom_tls};
