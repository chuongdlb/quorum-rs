//! Port of GoQuorum `internal/ethapi`, `eth/filters` and `eth/gasprice`.

pub mod account_api;
pub mod addrlock;
pub mod args;
pub mod backend;
pub mod goargs;
pub mod chain_backend;
pub mod gasprice;
pub mod eth_api;
pub mod filters;
pub mod marshal;
pub mod debug_api;
pub mod miner_api;
pub mod pool_api;
pub mod tracers;
pub mod tx_api;

/// POST of the async send callback (Go `http.Post(url, "application/json", body)`).
pub fn http_post(url: &str, body: &[u8]) -> Result<(), String> {
    use std::io::{Read, Write};
    let rest = url.strip_prefix("http://").ok_or_else(|| format!("unsupported protocol scheme in {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s = std::net::TcpStream::connect(&addr).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(10))).ok();
    write!(s, "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).map_err(|e| e.to_string())?;
    s.write_all(body).map_err(|e| e.to_string())?;
    let mut sink = Vec::new();
    let _ = s.read_to_end(&mut sink);
    Ok(())
}

use quorum_rpc::Api;
use std::sync::Arc;

fn api(namespace: &str, service: quorum_rpc::Service, public: bool) -> Api {
    Api { namespace: namespace.to_string(), version: "1.0".to_string(), service, public }
}

/// Go `ethapi.GetAPIs` (the QLight proxy variants are `PublicTransactionPoolApi` /
/// `PrivateAccountApi` with a proxy client) plus the filter API that `eth.Ethereum.APIs` adds.
pub fn get_apis(backend: Arc<dyn backend::Backend>, filter_timeout: std::time::Duration) -> Vec<Api> {
    let nonce_lock = Arc::new(addrlock::AddrLocker::default());
    // Go `NewPublicTransactionPoolProxyAPI` / `NewPrivateAccountProxyAPI`: with `ProxyEnabled()` (a QLight client)
    let proxy = backend.proxy_client();
    vec![
        api("eth", eth_api::PublicEthereumApi::new(backend.clone()).service(), true),
        api("eth", eth_api::PublicBlockChainApi::new(backend.clone()).service(), true),
        api("eth", tx_api::PublicTransactionPoolApi::new_proxy(backend.clone(), nonce_lock.clone(), proxy.clone()).service(), true),
        api("txpool", pool_api::PublicTxPoolApi::new(backend.clone()).service(), true),
        api("debug", pool_api::PublicDebugApi::new(backend.clone()).service(), true),
        api("debug", pool_api::PrivateDebugApi::new(backend.clone()).service(), false),
        api("debug", debug_api::EthPublicDebugApi::new(backend.clone()).service(), true),
        api("debug", debug_api::EthPrivateDebugApi::new(backend.clone()).service(), false),
        api("debug", tracers::TracerApi::new(backend.clone()).service(), false),
        api("eth", account_api::PublicAccountApi::new(backend.account_manager()).service(), true),
        api("personal", account_api::PrivateAccountApi::new_proxy(backend.clone(), nonce_lock, proxy).service(), false),
        api("eth", filters::PublicFilterApi::new(backend, filter_timeout).service(), true),
    ]
}

/// The `net` API (Go `NewPublicNetAPI`).
pub fn net_api(peer_count: pool_api::PeerCountFn, network_version: u64) -> Api {
    api("net", pool_api::PublicNetApi::new(peer_count, network_version).service(), true)
}
