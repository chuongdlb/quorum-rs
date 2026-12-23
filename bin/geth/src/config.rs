//! Port of `cmd/geth/config.go` and the setters of `cmd/utils/flags.go`: the defaults, the TOML
//! file (Go `dumpconfig` format) and the command line flags, applied in that order.

use crate::flags::Flags;
use quorum_common::{Address, U256};
use quorum_core::tx_pool::TxPoolConfig;
use quorum_ethapi::gasprice;
use quorum_node::Config as NodeConfig;
use std::time::Duration;

/// Go `ethconfig.QuorumLightClient`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuorumLightClient {
    pub use_: bool,
    pub psi: String,
    pub token_enabled: bool,
    pub token_value: String,
    pub token_management: String,
    pub rpc_tls: bool,
    pub rpc_tls_insecure_skip_verify: bool,
    pub rpc_tls_ca_cert: String,
    pub rpc_tls_cert: String,
    pub rpc_tls_key: String,
    pub server_node: String,
    pub server_node_rpc: String,
}

impl QuorumLightClient {
    /// Go `QuorumLightClient.Enabled`.
    pub fn enabled(&self) -> bool {
        self.use_
    }
}

/// The part of Go `ethconfig.Config` that this node uses.
#[derive(Clone)]
pub struct EthConfig {
    pub network_id: u64,
    /// "full", "fast", "snap" or "light"
    pub sync_mode: String,
    pub no_pruning: bool,
    pub no_prefetch: bool,
    pub tx_lookup_limit: u64,
    pub database_cache: usize,
    pub database_handles: i32,
    pub database_freezer: String,
    pub trie_clean_cache: usize,
    pub trie_clean_cache_journal: String,
    pub trie_clean_cache_rejournal: Duration,
    pub trie_dirty_cache: usize,
    pub trie_timeout: Duration,
    pub snapshot_cache: usize,
    pub preimages: bool,
    pub tx_pool: TxPoolConfig,
    pub gpo: gasprice::Config,
    pub rpc_gas_cap: u64,
    pub rpc_tx_fee_cap: f64,
    pub evm_call_timeout: Duration,
    // miner
    pub mine: bool,
    pub miner_threads: i64,
    pub etherbase: Option<Address>,
    pub miner_gas_price: U256,
    pub miner_gas_floor: u64,
    pub miner_gas_ceil: u64,
    pub miner_recommit: Duration,
    pub miner_extra_data: Vec<u8>,
    pub miner_noverify: bool,
    pub allowed_future_block_time: u64,
    // quorum
    pub multitenancy: bool,
    pub revert_reason: bool,
    pub privacy_marker: bool,
    pub private_trie_cache: bool,
    pub immutability_threshold: i64,
    pub emit_checkpoints: bool,
    pub raft_mode: bool,
    pub raft_block_time: Duration,
    pub raft_port: u16,
    pub raft_join_existing: bool,
    pub istanbul_request_timeout: Option<u64>,
    pub istanbul_block_period: Option<u64>,
    pub permissioned: bool,
    /// Go `QuorumLightServer`
    pub quorum_light_server: bool,
    /// Go `QuorumLightClient`
    pub quorum_light_client: QuorumLightClient,
}

impl Default for EthConfig {
    /// Go `ethconfig.Defaults`.
    fn default() -> EthConfig {
        EthConfig {
            network_id: 1337,
            sync_mode: "full".into(),
            no_pruning: false,
            no_prefetch: false,
            tx_lookup_limit: 2_350_000,
            database_cache: 768,
            database_handles: 0,
            database_freezer: String::new(),
            trie_clean_cache: 154,
            trie_clean_cache_journal: "triecache".into(),
            trie_clean_cache_rejournal: Duration::from_secs(60 * 60),
            trie_dirty_cache: 256,
            trie_timeout: Duration::from_secs(60 * 60),
            snapshot_cache: 102,
            preimages: false,
            tx_pool: TxPoolConfig::default(),
            gpo: gasprice::Config { blocks: 20, percentile: 60, ..gasprice::Config::default() },
            rpc_gas_cap: 25_000_000,
            rpc_tx_fee_cap: 1.0,
            evm_call_timeout: Duration::from_secs(5),
            mine: false,
            miner_threads: 0,
            etherbase: None,
            miner_gas_price: U256::from(1_000_000_000u64),
            miner_gas_floor: 700_000_000,
            miner_gas_ceil: 800_000_000,
            miner_recommit: Duration::from_secs(3),
            miner_extra_data: Vec::new(),
            miner_noverify: false,
            allowed_future_block_time: 0,
            multitenancy: false,
            revert_reason: false,
            privacy_marker: false,
            private_trie_cache: false,
            immutability_threshold: 3_162_240,
            emit_checkpoints: false,
            raft_mode: false,
            raft_block_time: Duration::from_millis(50),
            raft_port: 50400,
            raft_join_existing: false,
            istanbul_request_timeout: None,
            istanbul_block_period: None,
            permissioned: false,
            quorum_light_server: false,
            quorum_light_client: QuorumLightClient::default(),
        }
    }
}

/// Go `metrics.Config`: only part of the dump (the metrics are set up from the flags).
#[derive(Clone, Debug, PartialEq)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub enabled_expensive: bool,
    pub http: String,
    pub port: i64,
    pub enable_influxdb: bool,
    pub influxdb_endpoint: String,
    pub influxdb_database: String,
    pub influxdb_username: String,
    pub influxdb_password: String,
    pub influxdb_tags: String,
}

impl Default for MetricsConfig {
    /// Go `metrics.DefaultConfig`.
    fn default() -> MetricsConfig {
        MetricsConfig {
            enabled: false,
            enabled_expensive: false,
            http: "127.0.0.1".into(),
            port: 6060,
            enable_influxdb: false,
            influxdb_endpoint: "http://localhost:8086".into(),
            influxdb_database: "geth".into(),
            influxdb_username: "test".into(),
            influxdb_password: "test".into(),
            influxdb_tags: "host=localhost".into(),
        }
    }
}

/// Go `gethConfig`.
pub struct GethConfig {
    pub eth: EthConfig,
    pub node: NodeConfig,
    pub metrics: MetricsConfig,
    /// The decoded config file: the settings this node does not use are kept for `dumpconfig`
    /// (see `dumpconfig.rs`), so that a file survives the round trip.
    pub raw: toml::value::Table,
    /// `cfg.BootstrapNodes != nil` after the file was read
    pub bootstrap_set: bool,
    /// `cfg.BootstrapNodesV5 != nil` after the file was read
    pub bootstrap_v5_set: bool,
}

impl GethConfig {
    /// The defaults (`makeConfigNode` before the file is read).
    pub fn new() -> GethConfig {
        GethConfig { eth: EthConfig::default(), node: default_node_config(), metrics: MetricsConfig::default(), raw: Default::default(), bootstrap_set: false, bootstrap_v5_set: false }
    }
}

/// Go `applyMetricConfig`.
pub fn apply_metric_config(f: &Flags, m: &mut MetricsConfig) {
    if let Some(v) = f.metrics {
        m.enabled = v;
    }
    if let Some(v) = f.metrics_expensive {
        m.enabled_expensive = v;
    }
    if let Some(v) = &f.metrics_addr {
        m.http = v.clone();
    }
    if let Some(v) = f.metrics_port {
        m.port = v as i64;
    }
    if let Some(v) = f.metrics_influxdb {
        m.enable_influxdb = v;
    }
    if let Some(v) = &f.metrics_influxdb_endpoint {
        m.influxdb_endpoint = v.clone();
    }
    if let Some(v) = &f.metrics_influxdb_database {
        m.influxdb_database = v.clone();
    }
    if let Some(v) = &f.metrics_influxdb_username {
        m.influxdb_username = v.clone();
    }
    if let Some(v) = &f.metrics_influxdb_password {
        m.influxdb_password = v.clone();
    }
    if let Some(v) = &f.metrics_influxdb_tags {
        m.influxdb_tags = v.clone();
    }
}

/// Go `setBootstrapNodes` / `setBootstrapNodesV5` without `--bootnodes`: the mainnet bootnodes unless
/// the config file set the list.
pub fn set_default_bootnodes(f: &Flags, cfg: &mut GethConfig) {
    if f.bootnodes.is_some() {
        return;
    }
    let parse = |urls: &[&str], crit: bool| -> Vec<quorum_p2p::enode::Node> {
        urls.iter()
            .filter(|u| !u.is_empty())
            .filter_map(|u| match quorum_p2p::enode::Node::parse(quorum_p2p::enode::valid_schemes(), u) {
                Ok(n) => Some(n),
                Err(e) => {
                    if crit {
                        log::error!("Bootstrap URL invalid enode={} err={}", u, e);
                    }
                    None
                }
            })
            .collect()
    };
    if !cfg.bootstrap_set {
        cfg.node.p2p.bootstrap_nodes = parse(quorum_params::MAINNET_BOOTNODES, true);
    }
    if !cfg.bootstrap_v5_set {
        cfg.node.p2p.bootstrap_nodes_v5 = parse(quorum_params::V5_BOOTNODES, false);
    }
}

/// Go `defaultNodeConfig`.
pub fn default_node_config() -> NodeConfig {
    let mut cfg = quorum_node::defaults::default_config();
    cfg.name = "geth".into();
    cfg.version = quorum_params::version_with_commit("", "");
    cfg.http_modules.push("eth".into());
    cfg.ws_modules.push("eth".into());
    cfg.ipc_path = "geth.ipc".into();
    cfg
}

pub fn split_and_trim(input: &str) -> Vec<String> {
    input.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Go `time.ParseDuration` (the units Go's flags use).
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let orig = s;
    if s == "0" {
        return Ok(Duration::ZERO);
    }
    if s.is_empty() {
        return Err(format!("time: invalid duration \"{orig}\""));
    }
    let mut rest = s;
    let mut total = 0f64;
    while !rest.is_empty() {
        let num_end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        if num_end == 0 {
            return Err(format!("time: invalid duration \"{orig}\""));
        }
        let v: f64 = rest[..num_end].parse().map_err(|_| format!("time: invalid duration \"{orig}\""))?;
        rest = &rest[num_end..];
        let unit_end = rest.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        rest = &rest[unit_end..];
        let mult = match unit {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "" => return Err(format!("time: missing unit in duration \"{orig}\"")),
            _ => return Err(format!("time: unknown unit \"{unit}\" in duration \"{orig}\"")),
        };
        total += v * mult;
    }
    Ok(Duration::from_secs_f64(total))
}

fn is_set<T>(o: &Option<T>) -> bool {
    o.is_some()
}

/// Go `SetNodeConfig` (the supported part).
pub fn set_node_config(f: &Flags, cfg: &mut NodeConfig) -> Result<(), String> {
    // SetP2PConfig
    match (&f.nodekey, &f.nodekeyhex) {
        (Some(_), Some(_)) => return Err("Options \"nodekey\" and \"nodekeyhex\" are mutually exclusive".into()),
        (Some(file), None) => {
            cfg.p2p.private_key = Some(quorum_crypto::load_ecdsa(file).map_err(|e| format!("Option \"nodekey\": {e}"))?);
        }
        (None, Some(hexkey)) => {
            cfg.p2p.private_key = Some(quorum_crypto::hex_to_ecdsa(hexkey).map_err(|e| format!("Option \"nodekeyhex\": {e}"))?);
        }
        _ => {}
    }
    if let Some(n) = &f.nat {
        cfg.p2p.nat = quorum_p2p::nat::parse(n).map_err(|e| format!("Option nat: {e}"))?;
    }
    if let Some(p) = f.port {
        cfg.p2p.listen_addr = format!(":{p}");
    }
    if let Some(b) = &f.bootnodes {
        let mut nodes = Vec::new();
        let mut v5 = Vec::new();
        for url in split_and_trim(b) {
            nodes.push(quorum_p2p::enode::Node::parse(quorum_p2p::enode::valid_schemes(), &url).map_err(|e| format!("Bootstrap URL invalid enode={url} err={e}"))?);
            match quorum_p2p::enode::Node::parse(quorum_p2p::enode::valid_schemes(), &url) {
                Ok(n) => v5.push(n),
                Err(e) => log::error!("Bootstrap URL invalid enode={} err={}", url, e),
            }
        }
        cfg.p2p.bootstrap_nodes = nodes;
        cfg.p2p.bootstrap_nodes_v5 = v5;
    }
    if let Some(n) = f.maxpeers {
        cfg.p2p.max_peers = n;
    }
    if let Some(n) = f.maxpendpeers {
        cfg.p2p.max_pending_peers = n;
    }
    // `ctx.GlobalIsSet(NoDiscoverFlag.Name)`: given at all, whatever its value, so `--nodiscover=false` still disables discovery
    if f.nodiscover.is_some() {
        cfg.p2p.no_discovery = true;
    }
    if let Some(v) = f.v5disc {
        cfg.p2p.discovery_v5 = v;
    }
    if let Some(nr) = &f.netrestrict {
        if !nr.is_empty() {
            cfg.p2p.net_restrict = Some(quorum_p2p::netutil::Netlist::parse(nr).map_err(|e| format!("Option \"netrestrict\": {e}"))?);
        }
    }
    // setIPC
    if f.ipcdisable == Some(true) && f.ipcpath.is_some() {
        return Err("Flags --ipcdisable, --ipcpath can't be used at the same time".into());
    }
    if f.ipcdisable == Some(true) {
        cfg.ipc_path.clear();
    } else if let Some(p) = &f.ipcpath {
        cfg.ipc_path = p.clone();
    }
    // setHTTP
    if f.http == Some(true) && cfg.http_host.is_empty() {
        cfg.http_host = f.http_addr.clone().unwrap_or_else(|| "127.0.0.1".into());
    }
    if let Some(p) = f.http_port {
        cfg.http_port = p;
    }
    if let Some(c) = &f.http_corsdomain {
        cfg.http_cors = split_and_trim(c);
    }
    if let Some(a) = &f.http_api {
        cfg.http_modules = split_and_trim(a);
    }
    if let Some(v) = &f.http_vhosts {
        cfg.http_virtual_hosts = split_and_trim(v);
    }
    if let Some(p) = &f.http_rpcprefix {
        cfg.http_path_prefix = p.clone();
    }
    if let Some(v) = f.rpc_allow_unprotected_txs {
        cfg.allow_unprotected_txs = v;
    }
    // setWS
    if f.ws == Some(true) && cfg.ws_host.is_empty() {
        cfg.ws_host = f.ws_addr.clone().unwrap_or_else(|| "127.0.0.1".into());
    }
    if let Some(p) = f.ws_port {
        cfg.ws_port = p;
    }
    if let Some(o) = &f.ws_origins {
        cfg.ws_origins = split_and_trim(o);
    }
    if let Some(a) = &f.ws_api {
        cfg.ws_modules = split_and_trim(a);
    }
    if let Some(p) = &f.ws_rpcprefix {
        cfg.ws_path_prefix = p.clone();
    }
    // setNodeUserIdent / setDataDir / setRaftLogDir
    if let Some(id) = &f.identity {
        if !id.is_empty() {
            cfg.user_ident = id.clone();
        }
    }
    if let Some(d) = &f.datadir {
        cfg.data_dir = d.clone();
    }
    // Go `setRaftLogDir`: the flag, else always the data directory (a file's value is replaced)
    cfg.raft_log_dir = f.raftlogdir.clone().unwrap_or_else(|| cfg.data_dir.clone());
    if let Some(k) = &f.keystore {
        cfg.key_store_dir = k.clone();
    }
    if let Some(v) = f.lightkdf {
        cfg.use_lightweight_kdf = v;
    }
    if f.nousb.is_some() {
        log::warn!("Option nousb is deprecated and USB is deactivated by default. Use --usb to enable");
    }
    if let Some(v) = f.usb {
        cfg.usb = v;
    }
    if let Some(v) = f.allow_insecure_unlock {
        cfg.insecure_unlock_allowed = v;
    }
    // Quorum
    if let Some(v) = f.permissioned {
        cfg.enable_node_permission = v;
    }
    if let Some(v) = f.multitenancy {
        cfg.enable_multitenancy = v;
    }
    Ok(())
}

/// Go `setNodeKey` of `SetQP2PConfig` (`SetP2PConfig` has the same for the main server).
fn qp2p_node_key(f: &Flags) -> Result<Option<quorum_crypto::PrivateKey>, String> {
    match (&f.nodekey, &f.nodekeyhex) {
        (Some(_), Some(_)) => Err("Options \"nodekey\" and \"nodekeyhex\" are mutually exclusive".into()),
        (Some(file), None) => Ok(Some(quorum_crypto::load_ecdsa(file).map_err(|e| format!("Option \"nodekey\": {e}"))?)),
        (None, Some(hexkey)) => Ok(Some(quorum_crypto::hex_to_ecdsa(hexkey).map_err(|e| format!("Option \"nodekeyhex\": {e}"))?)),
        _ => Ok(None),
    }
}

/// Go `SetQP2PConfig`.
fn set_qp2p_config(f: &Flags, cfg: &mut quorum_p2p::server::Config) -> Result<(), String> {
    if let Some(k) = qp2p_node_key(f)? {
        cfg.private_key = Some(k);
    }
    cfg.nat = None;
    if let Some(p) = f.qlight_server_p2p_port {
        cfg.listen_addr = format!(":{p}");
    }
    cfg.enable_node_permission = f.qlight_server_p2p_permissioning.is_some();
    cfg.max_peers = 10;
    if let Some(n) = f.qlight_server_p2p_maxpeers {
        cfg.max_peers = n.max(0) as usize;
    }
    if let Some(nr) = &f.qlight_server_p2p_netrestrict {
        if !nr.is_empty() {
            cfg.net_restrict = Some(quorum_p2p::netutil::Netlist::parse(nr).map_err(|e| format!("Option \"qlight.server.p2p.netrestrict\": {e}"))?);
        }
    }
    cfg.max_pending_peers = 0;
    cfg.no_discovery = true;
    cfg.discovery_v5 = false;
    cfg.no_dial = true;
    Ok(())
}

/// Go `SetQLightConfig`.
pub fn set_qlight_config(f: &Flags, node: &mut NodeConfig, eth: &mut EthConfig) -> Result<(), String> {
    use quorum_p2p::qlight_transport as qt;
    // `SetNodeConfig` applied the qlight p2p settings to a QP2P read from the config file
    if let Some(q) = node.qp2p.as_mut() {
        set_qp2p_config(f, q)?;
    }
    if f.qlight_server.is_some() {
        eth.quorum_light_server = f.qlight_server.unwrap_or(false);
    }
    if eth.quorum_light_server {
        if node.qp2p.is_none() {
            let mut q = quorum_p2p::server::Config { listen_addr: ":30305".into(), max_peers: 10, nat: None, no_dial: true, no_discovery: true, ..Default::default() };
            set_qp2p_config(f, &mut q)?;
            node.qp2p = Some(q);
        }
        // Go `stack.QServer().SetNewTransportFunc(p2p.NewQlightServerTransport)` (makeConfigNode)
        if let Some(q) = node.qp2p.as_mut() {
            q.new_transport = Some(std::sync::Arc::new(|c, d| Box::pin(qt::new_qlight_server_transport(c, d))));
        }
    } else {
        node.qp2p = None;
    }

    let mut c = QuorumLightClient::default();
    if f.qlight_client.is_some() {
        c.use_ = f.qlight_client.unwrap_or(false);
    }
    c.psi = "private".into();
    if let Some(v) = &f.qlight_client_psi {
        c.psi = v.clone();
    }
    if f.qlight_client_token_enabled.is_some() {
        c.token_enabled = f.qlight_client_token_enabled.unwrap_or(false);
    }
    if let Some(v) = &f.qlight_client_token_value {
        c.token_value = v.clone();
    }
    c.token_management = "client-security-plugin".into();
    if let Some(v) = &f.qlight_client_token_management {
        c.token_management = v.clone();
    }
    if !matches!(c.token_management.as_str(), "none" | "external" | "client-security-plugin") {
        return Err(format!("Invalid value specified '{}' for flag '{}'.", c.token_management, "qlight.client.token.management"));
    }
    if f.qlight_client_rpc_tls.is_some() {
        c.rpc_tls = f.qlight_client_rpc_tls.unwrap_or(false);
    }
    if let Some(v) = &f.qlight_client_rpc_tls_cacert {
        c.rpc_tls_ca_cert = v.clone();
    }
    if f.qlight_client_rpc_tls_insecureskipverify.is_some() {
        c.rpc_tls_insecure_skip_verify = f.qlight_client_rpc_tls_insecureskipverify.unwrap_or(false);
    }
    match (&f.qlight_client_rpc_tls_cert, &f.qlight_client_rpc_tls_key) {
        (Some(cert), Some(key)) => {
            c.rpc_tls_cert = cert.clone();
            c.rpc_tls_key = key.clone();
        }
        (Some(_), None) => return Err("'qlight.client.rpc.tls.cert' specified without specifying 'qlight.client.rpc.tls.key'".into()),
        (None, Some(_)) => return Err("'qlight.client.rpc.tls.key' specified without specifying 'qlight.client.rpc.tls.cert'".into()),
        (None, None) => {}
    }
    if let Some(v) = &f.qlight_client_servernoderpc {
        c.server_node_rpc = v.clone();
    }
    if let Some(v) = &f.qlight_client_servernode {
        c.server_node = v.clone();
    }
    if c.enabled() {
        if f.mine.unwrap_or(false) {
            return Err("QLight clients do not support mining".into());
        }
        if c.server_node.is_empty() {
            return Err("Please specify the 'qlight.client.serverNode' when running a qlight client.".into());
        }
        if c.server_node_rpc.is_empty() {
            return Err("Please specify the 'qlight.client.serverNodeRPC' when running a qlight client.".into());
        }
        // Go `enode.MustParse`
        let n = quorum_p2p::enode::parse_v4(&c.server_node).unwrap_or_else(|e| panic!("{e}"));
        node.p2p.static_nodes = vec![n];
        log::info!("The node is configured to run as a qlight client. 'maxpeers' is overridden to `1` and the P2P listener is disabled.");
        node.p2p.max_peers = 1;
        // force the qlight client node to disable the local P2P listener
        node.p2p.listen_addr = String::new();
        // Go `stack.Server().SetNewTransportFunc(p2p.NewQlightClientTransport)` (makeConfigNode)
        node.p2p.new_transport = Some(std::sync::Arc::new(|c, d| Box::pin(qt::new_qlight_client_transport(c, d))));
    }
    eth.quorum_light_client = c;
    Ok(())
}

/// Go `readQLightClientTLSConfig`.
pub fn read_qlight_client_tls_config(f: &Flags) -> Result<Option<quorum_qlight::TlsConfigs>, String> {
    if f.qlight_tls.is_none() {
        return Ok(None);
    }
    let Some(ca) = &f.qlight_tls_cacerts else {
        return Err("QLight tls flag is set but no client certificate authorities has been provided".into());
    };
    let server_name = {
        let n = quorum_p2p::enode::parse_v4(f.qlight_client_servernode.as_deref().unwrap_or("")).unwrap_or_else(|e| panic!("{e}"));
        n.ip().map(|i| i.to_string()).unwrap_or_else(|| "<nil>".into())
    };
    quorum_qlight::new_tls_config(&quorum_qlight::TlsConfig {
        ca_cert_file_name: ca.clone(),
        cert_file_name: f.qlight_tls_cert.clone().unwrap_or_default(),
        key_file_name: f.qlight_tls_key.clone().unwrap_or_default(),
        server_name,
        cipher_suites: f.qlight_tls_ciphersuites.clone().unwrap_or_default(),
        ..Default::default()
    })
    .map(Some)
    .map_err(|e| format!("Unable to load the specified tls configuration: {e}"))
}

/// Go `readQLightServerTLSConfig`.
pub fn read_qlight_server_tls_config(f: &Flags) -> Result<Option<quorum_qlight::TlsConfigs>, String> {
    if f.qlight_tls.is_none() {
        return Ok(None);
    }
    if f.qlight_tls_cert.is_none() {
        return Err("QLight TLS is enabled but no server certificate has been provided".into());
    }
    if f.qlight_tls_key.is_none() {
        return Err("QLight TLS is enabled but no server key has been provided".into());
    }
    quorum_qlight::new_tls_config(&quorum_qlight::TlsConfig {
        cert_file_name: f.qlight_tls_cert.clone().unwrap_or_default(),
        key_file_name: f.qlight_tls_key.clone().unwrap_or_default(),
        client_ca_cert_file_name: f.qlight_tls_cacerts.clone().unwrap_or_default(),
        client_auth: f.qlight_tls_clientauth.unwrap_or(0) as i32,
        cipher_suites: f.qlight_tls_ciphersuites.clone().unwrap_or_default(),
        ..Default::default()
    })
    .map(Some)
    .map_err(|e| format!("QLight TLS - unable to read server tls configuration: {e}"))
}

/// Go `SetEthConfig` (the supported part).
pub fn set_eth_config(f: &Flags, cfg: &mut EthConfig) -> Result<(), String> {
    // setGPO
    if let Some(v) = f.gpo_blocks {
        cfg.gpo.blocks = v as isize;
    }
    if let Some(v) = f.gpo_percentile {
        cfg.gpo.percentile = v as isize;
    }
    if let Some(v) = f.gpo_maxprice {
        cfg.gpo.max_price = Some(U256::from(v.max(0) as u64));
    }
    // setTxPool
    let p = &mut cfg.tx_pool;
    if let Some(l) = &f.txpool_locals {
        for account in split_and_trim(l) {
            let a = quorum_common::hexutil::decode(&account).ok().filter(|b| b.len() == 20).ok_or_else(|| format!("Invalid account in --txpool.locals: {account}"))?;
            p.locals.push(Address::from_slice(&a));
        }
    }
    if let Some(v) = f.txpool_nolocals {
        p.no_locals = v;
    }
    if let Some(v) = &f.txpool_journal {
        p.journal = v.clone();
    }
    if let Some(v) = &f.txpool_rejournal {
        p.rejournal = parse_duration(v)?;
    }
    if let Some(v) = f.txpool_pricelimit {
        p.price_limit = v;
    }
    if let Some(v) = f.txpool_pricebump {
        p.price_bump = v;
    }
    if let Some(v) = f.txpool_accountslots {
        p.account_slots = v;
    }
    if let Some(v) = f.txpool_globalslots {
        p.global_slots = v;
    }
    if let Some(v) = f.txpool_accountqueue {
        p.account_queue = v;
    }
    if let Some(v) = f.txpool_globalqueue {
        p.global_queue = v;
    }
    if let Some(v) = &f.txpool_lifetime {
        p.lifetime = parse_duration(v)?;
    }
    // setMiner
    if let Some(v) = f.mine {
        cfg.mine = v;
    }
    if let Some(v) = f.miner_threads {
        cfg.miner_threads = v;
    }
    if let Some(v) = &f.miner_etherbase {
        let b = quorum_common::hexutil::decode(v).ok().filter(|b| b.len() == 20).ok_or_else(|| format!("Invalid miner etherbase: {v}"))?;
        cfg.etherbase = Some(Address::from_slice(&b));
    }
    if let Some(v) = &f.miner_extradata {
        cfg.miner_extra_data = v.as_bytes().to_vec();
    }
    if let Some(v) = f.miner_gastarget {
        cfg.miner_gas_floor = v;
    }
    if let Some(v) = f.miner_gaslimit {
        cfg.miner_gas_ceil = v;
    }
    if let Some(v) = &f.miner_gasprice {
        cfg.miner_gas_price = U256::from_str_radix(v, 10).map_err(|e| format!("invalid --miner.gasprice: {e}"))?;
    }
    if let Some(v) = &f.miner_recommit {
        cfg.miner_recommit = parse_duration(v)?;
    }
    if let Some(v) = f.miner_noverify {
        cfg.miner_noverify = v;
    }
    if let Some(v) = f.allowedfutureblocktime {
        cfg.allowed_future_block_time = v;
    }
    // sync / cache
    if let Some(v) = &f.syncmode {
        if !matches!(v.as_str(), "full" | "fast" | "snap" | "light") {
            return Err(format!("invalid sync mode {v:?}"));
        }
        cfg.sync_mode = v.clone();
    }
    if let Some(v) = f.networkid {
        cfg.network_id = v;
    }
    let cache = f.cache.unwrap_or(1024);
    let any_cache = is_set(&f.cache);
    if any_cache || is_set(&f.cache_database) {
        cfg.database_cache = cache * f.cache_database.unwrap_or(50) / 100;
    }
    if let Some(a) = &f.datadir_ancient {
        cfg.database_freezer = a.clone();
    }
    if let Some(m) = &f.gcmode {
        if m != "full" && m != "archive" {
            return Err("--gcmode must be either 'full' or 'archive'".into());
        }
        cfg.no_pruning = m == "archive";
    }
    if let Some(v) = f.cache_noprefetch {
        cfg.no_prefetch = v;
    }
    // Quorum forces preimages on (`if true || ...` in Go)
    cfg.preimages = true;
    log::info!("Enabling recording of key preimages since archive mode is used");
    if let Some(v) = f.txlookuplimit {
        cfg.tx_lookup_limit = v;
    }
    if f.gcmode.as_deref() == Some("archive") && cfg.tx_lookup_limit != 0 {
        cfg.tx_lookup_limit = 0;
    }
    if any_cache || is_set(&f.cache_trie) {
        cfg.trie_clean_cache = cache * f.cache_trie.unwrap_or(15) / 100;
    }
    if let Some(v) = &f.cache_trie_journal {
        cfg.trie_clean_cache_journal = v.clone();
    }
    if let Some(v) = &f.cache_trie_rejournal {
        cfg.trie_clean_cache_rejournal = parse_duration(v)?;
    }
    if any_cache || is_set(&f.cache_gc) {
        cfg.trie_dirty_cache = cache * f.cache_gc.unwrap_or(25) / 100;
    }
    if any_cache || is_set(&f.cache_snapshot) {
        cfg.snapshot_cache = cache * f.cache_snapshot.unwrap_or(10) / 100;
    }
    // --snapshot defaults to true
    if f.snapshot == Some(false) && cfg.sync_mode != "snap" {
        cfg.trie_clean_cache += cfg.snapshot_cache;
        cfg.snapshot_cache = 0;
    }
    if let Some(v) = f.rpc_gascap {
        cfg.rpc_gas_cap = v;
    }
    if let Some(v) = f.rpc_txfeecap {
        cfg.rpc_tx_fee_cap = v;
    }
    // Quorum
    cfg.evm_call_timeout = Duration::from_secs(f.vm_calltimeout.unwrap_or(5));
    cfg.multitenancy = f.multitenancy.unwrap_or(false);
    cfg.revert_reason = f.revertreason.unwrap_or(false);
    cfg.privacy_marker = f.privacymarker_enable.unwrap_or(false);
    cfg.private_trie_cache = f.privatetriecache_enable.unwrap_or(false);
    cfg.immutability_threshold = f.immutabilitythreshold.unwrap_or(3_162_240);
    cfg.emit_checkpoints = f.emitcheckpoints.unwrap_or(false);
    cfg.permissioned = f.permissioned.unwrap_or(false);
    // Go `setRaft`: `cfg.RaftMode = ctx.GlobalBool(RaftModeFlag.Name)` (the flag overrides the config file)
    cfg.raft_mode = f.raft.unwrap_or(false);
    if let Some(v) = f.raftblocktime {
        cfg.raft_block_time = Duration::from_millis(v);
    }
    if let Some(v) = f.raftport {
        cfg.raft_port = v;
    }
    cfg.raft_join_existing = f.raftjoinexisting.map_or(false, |v| v > 0);
    // Go `setIstanbul`
    if f.istanbul_requesttimeout.is_some() {
        log::warn!("WARNING: The flag --istanbul.requesttimeout is deprecated and will be removed in the future, please use ibft.requesttimeoutseconds on genesis file");
    }
    if f.istanbul_requesttimeout.is_some() {
        cfg.istanbul_request_timeout = f.istanbul_requesttimeout;
    }
    if f.istanbul_blockperiod.is_some() {
        log::warn!("WARNING: The flag --istanbul.blockperiod is deprecated and will be removed in the future, please use ibft.blockperiodseconds on genesis file");
    }
    if f.istanbul_blockperiod.is_some() {
        cfg.istanbul_block_period = f.istanbul_blockperiod;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// TOML (the `dumpconfig` format: [Eth], [Eth.Miner], [Eth.TxPool], [Eth.GPO], [Node], [Node.P2P])
// ---------------------------------------------------------------------------------------------

fn table_get<'a>(t: &'a toml::value::Table, key: &str) -> Option<&'a toml::Value> {
    t.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
}

fn as_u64(v: &toml::Value) -> Option<u64> {
    v.as_integer().map(|i| i as u64)
}

fn as_str_list(v: &toml::Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn dur_of(v: &toml::Value) -> Option<Duration> {
    match v {
        toml::Value::Integer(n) => Some(Duration::from_nanos(*n as u64)),
        toml::Value::String(s) => parse_duration(s).ok(),
        _ => None,
    }
}

/// Go decodes a `p2p.Config` table (`[Node.P2P]`, `[Node.QP2P]`): every key of `p2p.Config` that has a TOML name.
/// `section` is the table name, for the error of the `NAT` key.
#[allow(clippy::too_many_arguments)]
fn apply_p2p_table(file: &str, text: &str, section: &str, p: &toml::value::Table, q: &mut quorum_p2p::server::Config, set_bootstrap: &mut bool, set_bootstrap_v5: &mut bool) -> Result<(), String> {
    if let Some(v) = table_get(p, "MaxPeers").and_then(as_u64) {
        q.max_peers = v as usize;
    }
    if let Some(v) = table_get(p, "MaxPendingPeers").and_then(as_u64) {
        q.max_pending_peers = v as usize;
    }
    if let Some(v) = table_get(p, "NoDiscovery").and_then(|v| v.as_bool()) {
        q.no_discovery = v;
    }
    if let Some(v) = table_get(p, "DiscoveryV5").and_then(|v| v.as_bool()) {
        q.discovery_v5 = v;
    }
    if let Some(v) = table_get(p, "ListenAddr").and_then(|v| v.as_str()) {
        q.listen_addr = v.to_string();
    }
    // `nat.Interface` has no TOML decoder in Go: any value is an error
    if let Some(v) = table_get(p, "NAT") {
        let (kind, need) = match v {
            toml::Value::String(_) => ("string", ""),
            toml::Value::Integer(_) => ("integer", ""),
            toml::Value::Float(_) => ("float", ""),
            toml::Value::Boolean(_) => ("boolean", ""),
            toml::Value::Datetime(_) => ("datetime", ""),
            toml::Value::Array(_) => ("array", " (need slice)"),
            toml::Value::Table(_) => ("table", ""),
        };
        let mut in_p2p = false;
        let mut line = 0;
        for (i, l) in text.lines().enumerate() {
            let t = l.trim();
            if t.starts_with('[') {
                in_p2p = t.trim_matches(|c| c == '[' || c == ']').trim().eq_ignore_ascii_case(section);
            } else if in_p2p && t.split('=').next().map(|k| k.trim().eq_ignore_ascii_case("NAT")).unwrap_or(false) && t.contains('=') {
                line = i + 1;
            }
        }
        return Err(format!("{file}, line {line}: (p2p.Config.NAT) cannot unmarshal TOML {kind} into nat.Interface{need}"));
    }
    if let Some(v) = table_get(p, "NoDial").and_then(|v| v.as_bool()) {
        q.no_dial = v;
    }
    let nodes = |key: &str, v: &toml::Value, static_: bool| -> Result<Vec<quorum_p2p::enode::Node>, String> {
        as_str_list(v)
            .iter()
            .map(|u| {
                let r = if static_ { quorum_p2p::enode::Node::parse_static(u) } else { quorum_p2p::enode::Node::parse(quorum_p2p::enode::valid_schemes(), u) };
                r.map_err(|e| format!("{file}: {key}: {e}"))
            })
            .collect()
    };
    if let Some(v) = table_get(p, "BootstrapNodes") {
        q.bootstrap_nodes = nodes("BootstrapNodes", v, false)?;
        *set_bootstrap = true;
    }
    if let Some(v) = table_get(p, "BootstrapNodesV5") {
        q.bootstrap_nodes_v5 = nodes("BootstrapNodesV5", v, false)?;
        *set_bootstrap_v5 = true;
    }
    if let Some(v) = table_get(p, "StaticNodes") {
        q.static_nodes = nodes("StaticNodes", v, true)?;
    }
    if let Some(v) = table_get(p, "TrustedNodes") {
        q.trusted_nodes = nodes("TrustedNodes", v, true)?;
    }
    if let Some(v) = table_get(p, "DialRatio").and_then(as_u64) {
        q.dial_ratio = v as usize;
    }
    if let Some(v) = table_get(p, "NodeDatabase").and_then(|v| v.as_str()) {
        q.node_database = v.to_string();
    }
    if let Some(v) = table_get(p, "EnableMsgEvents").and_then(|v| v.as_bool()) {
        q.enable_msg_events = v;
    }
    if let Some(v) = table_get(p, "EnableNodePermission").and_then(|v| v.as_bool()) {
        q.enable_node_permission = v;
    }
    if let Some(v) = table_get(p, "DataDir").and_then(|v| v.as_str()) {
        q.data_dir = v.to_string();
    }
    if let Some(v) = table_get(p, "NetRestrict") {
        q.net_restrict = Some(quorum_p2p::netutil::Netlist::parse(&as_str_list(v).join(",")).map_err(|e| format!("{file}: NetRestrict: {e}"))?);
    }
    Ok(())
}

/// Go `loadConfig`: decodes the TOML file over the defaults. Keys are matched case
/// insensitively; the fields this node does not use are ignored.
pub fn load_config(file: &str, cfg: &mut GethConfig) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let doc: toml::Value = toml::from_str(&text).map_err(|e| format!("{file}, {e}"))?;
    let root = doc.as_table().ok_or("config is not a table")?;
    cfg.raw = root.clone();
    let (mut set_bootstrap, mut set_bootstrap_v5) = (false, false);

    if let Some(toml::Value::Table(e)) = table_get(root, "Eth") {
        let c = &mut cfg.eth;
        macro_rules! set {
            ($k:expr, $f:ident, $conv:expr) => {
                if let Some(v) = table_get(e, $k) {
                    if let Some(x) = $conv(v) {
                        c.$f = x;
                    }
                }
            };
        }
        set!("NetworkId", network_id, as_u64);
        set!("SyncMode", sync_mode, |v: &toml::Value| v.as_str().map(String::from));
        set!("NoPruning", no_pruning, |v: &toml::Value| v.as_bool());
        set!("NoPrefetch", no_prefetch, |v: &toml::Value| v.as_bool());
        set!("TxLookupLimit", tx_lookup_limit, as_u64);
        set!("DatabaseCache", database_cache, |v: &toml::Value| as_u64(v).map(|x| x as usize));
        set!("DatabaseFreezer", database_freezer, |v: &toml::Value| v.as_str().map(String::from));
        set!("TrieCleanCache", trie_clean_cache, |v: &toml::Value| as_u64(v).map(|x| x as usize));
        set!("TrieCleanCacheJournal", trie_clean_cache_journal, |v: &toml::Value| v.as_str().map(String::from));
        set!("TrieCleanCacheRejournal", trie_clean_cache_rejournal, dur_of);
        set!("TrieDirtyCache", trie_dirty_cache, |v: &toml::Value| as_u64(v).map(|x| x as usize));
        set!("TrieTimeout", trie_timeout, dur_of);
        set!("SnapshotCache", snapshot_cache, |v: &toml::Value| as_u64(v).map(|x| x as usize));
        set!("Preimages", preimages, |v: &toml::Value| v.as_bool());
        set!("RPCGasCap", rpc_gas_cap, as_u64);
        set!("RPCTxFeeCap", rpc_tx_fee_cap, |v: &toml::Value| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
        set!("EVMCallTimeOut", evm_call_timeout, dur_of);
        if let Some(toml::Value::Table(m)) = table_get(e, "Miner") {
            if let Some(v) = table_get(m, "Etherbase").and_then(|v| v.as_str()) {
                let b = quorum_common::hexutil::decode(v).ok().filter(|b| b.len() == 20).ok_or_else(|| format!("{file}: Miner.Etherbase: invalid address {v}"))?;
                c.etherbase = Some(Address::from_slice(&b));
            }
            if let Some(v) = table_get(m, "ExtraData").and_then(|v| v.as_str()) {
                c.miner_extra_data = quorum_common::hexutil::decode(v).map_err(|e| format!("{file}: Miner.ExtraData: {e}"))?;
            }
            if let Some(v) = table_get(m, "GasFloor").and_then(as_u64) {
                c.miner_gas_floor = v;
            }
            if let Some(v) = table_get(m, "GasCeil").and_then(as_u64) {
                c.miner_gas_ceil = v;
            }
            if let Some(v) = table_get(m, "GasPrice").and_then(|v| v.as_integer()) {
                c.miner_gas_price = U256::from(v as u64);
            }
            if let Some(v) = table_get(m, "Recommit").and_then(dur_of) {
                c.miner_recommit = v;
            }
            if let Some(v) = table_get(m, "Noverify").and_then(|v| v.as_bool()) {
                c.miner_noverify = v;
            }
            if let Some(v) = table_get(m, "AllowedFutureBlockTime").and_then(as_u64) {
                c.allowed_future_block_time = v;
            }
        }
        if let Some(toml::Value::Table(p)) = table_get(e, "TxPool") {
            let t = &mut c.tx_pool;
            if let Some(v) = table_get(p, "NoLocals").and_then(|v| v.as_bool()) {
                t.no_locals = v;
            }
            if let Some(v) = table_get(p, "Journal").and_then(|v| v.as_str()) {
                t.journal = v.to_string();
            }
            if let Some(v) = table_get(p, "Rejournal").and_then(dur_of) {
                t.rejournal = v;
            }
            if let Some(v) = table_get(p, "PriceLimit").and_then(as_u64) {
                t.price_limit = v;
            }
            if let Some(v) = table_get(p, "PriceBump").and_then(as_u64) {
                t.price_bump = v;
            }
            if let Some(v) = table_get(p, "AccountSlots").and_then(as_u64) {
                t.account_slots = v;
            }
            if let Some(v) = table_get(p, "GlobalSlots").and_then(as_u64) {
                t.global_slots = v;
            }
            if let Some(v) = table_get(p, "AccountQueue").and_then(as_u64) {
                t.account_queue = v;
            }
            if let Some(v) = table_get(p, "GlobalQueue").and_then(as_u64) {
                t.global_queue = v;
            }
            if let Some(v) = table_get(p, "Lifetime").and_then(dur_of) {
                t.lifetime = v;
            }
            if let Some(v) = table_get(p, "Locals") {
                t.locals = as_str_list(v)
                    .iter()
                    .map(|a| quorum_common::hexutil::decode(a).ok().filter(|b| b.len() == 20).map(|b| Address::from_slice(&b)).ok_or_else(|| format!("{file}: TxPool.Locals: invalid address {a}")))
                    .collect::<Result<_, _>>()?;
            }
        }
        if let Some(toml::Value::Table(i)) = table_get(e, "Istanbul") {
            if let Some(v) = table_get(i, "RequestTimeout").and_then(as_u64) {
                c.istanbul_request_timeout = Some(v);
            }
            if let Some(v) = table_get(i, "BlockPeriod").and_then(as_u64) {
                c.istanbul_block_period = Some(v);
            }
        }
        if let Some(toml::Value::Table(g)) = table_get(e, "GPO") {
            if let Some(v) = table_get(g, "Blocks").and_then(as_u64) {
                c.gpo.blocks = v as isize;
            }
            if let Some(v) = table_get(g, "Percentile").and_then(as_u64) {
                c.gpo.percentile = v as isize;
            }
            if let Some(v) = table_get(g, "MaxPrice").and_then(|v| v.as_integer()) {
                c.gpo.max_price = Some(U256::from(v as u64));
            }
            if let Some(v) = table_get(g, "Default").and_then(|v| v.as_integer()) {
                c.gpo.default = Some(U256::from(v as u64));
            }
        }
    }

    if let Some(toml::Value::Table(n)) = table_get(root, "Node") {
        let c = &mut cfg.node;
        if let Some(v) = table_get(n, "DataDir").and_then(|v| v.as_str()) {
            c.data_dir = v.to_string();
        }
        if let Some(v) = table_get(n, "UserIdent").and_then(|v| v.as_str()) {
            c.user_ident = v.to_string();
        }
        if let Some(v) = table_get(n, "RaftLogDir").and_then(|v| v.as_str()) {
            c.raft_log_dir = v.to_string();
        }
        if let Some(v) = table_get(n, "ExternalSigner").and_then(|v| v.as_str()) {
            c.external_signer = v.to_string();
        }
        if let Some(v) = table_get(n, "NoUSB").and_then(|v| v.as_bool()) {
            c.no_usb = v;
        }
        if let Some(v) = table_get(n, "USB").and_then(|v| v.as_bool()) {
            c.usb = v;
        }
        if let Some(v) = table_get(n, "SmartCardDaemonPath").and_then(|v| v.as_str()) {
            c.smart_card_daemon_path = v.to_string();
        }
        if let Some(v) = table_get(n, "WSExposeAll").and_then(|v| v.as_bool()) {
            c.ws_expose_all = v;
        }
        if let Some(v) = table_get(n, "GraphQLCors") {
            c.graphql_cors = as_str_list(v);
        }
        if let Some(v) = table_get(n, "GraphQLVirtualHosts") {
            c.graphql_virtual_hosts = as_str_list(v);
        }
        if let Some(toml::Value::Table(t)) = table_get(n, "HTTPTimeouts") {
            if let Some(v) = table_get(t, "ReadTimeout").and_then(dur_of) {
                c.http_timeouts.read_timeout = v;
            }
            if let Some(v) = table_get(t, "WriteTimeout").and_then(dur_of) {
                c.http_timeouts.write_timeout = v;
            }
            if let Some(v) = table_get(t, "IdleTimeout").and_then(dur_of) {
                c.http_timeouts.idle_timeout = v;
            }
        }
        if let Some(v) = table_get(n, "KeyStoreDir").and_then(|v| v.as_str()) {
            c.key_store_dir = v.to_string();
        }
        if let Some(v) = table_get(n, "UseLightweightKDF").and_then(|v| v.as_bool()) {
            c.use_lightweight_kdf = v;
        }
        if let Some(v) = table_get(n, "InsecureUnlockAllowed").and_then(|v| v.as_bool()) {
            c.insecure_unlock_allowed = v;
        }
        if let Some(v) = table_get(n, "IPCPath").and_then(|v| v.as_str()) {
            c.ipc_path = v.to_string();
        }
        if let Some(v) = table_get(n, "HTTPHost").and_then(|v| v.as_str()) {
            c.http_host = v.to_string();
        }
        if let Some(v) = table_get(n, "HTTPPort").and_then(|v| v.as_integer()) {
            c.http_port = v;
        }
        if let Some(v) = table_get(n, "HTTPCors") {
            c.http_cors = as_str_list(v);
        }
        if let Some(v) = table_get(n, "HTTPVirtualHosts") {
            c.http_virtual_hosts = as_str_list(v);
        }
        if let Some(v) = table_get(n, "HTTPModules") {
            c.http_modules = as_str_list(v);
        }
        if let Some(v) = table_get(n, "HTTPPathPrefix").and_then(|v| v.as_str()) {
            c.http_path_prefix = v.to_string();
        }
        if let Some(v) = table_get(n, "WSHost").and_then(|v| v.as_str()) {
            c.ws_host = v.to_string();
        }
        if let Some(v) = table_get(n, "WSPort").and_then(|v| v.as_integer()) {
            c.ws_port = v;
        }
        if let Some(v) = table_get(n, "WSOrigins") {
            c.ws_origins = as_str_list(v);
        }
        if let Some(v) = table_get(n, "WSModules") {
            c.ws_modules = as_str_list(v);
        }
        if let Some(v) = table_get(n, "WSPathPrefix").and_then(|v| v.as_str()) {
            c.ws_path_prefix = v.to_string();
        }
        if let Some(v) = table_get(n, "AllowUnprotectedTxs").and_then(|v| v.as_bool()) {
            c.allow_unprotected_txs = v;
        }
        if let Some(v) = table_get(n, "EnableNodePermission").and_then(|v| v.as_bool()) {
            c.enable_node_permission = v;
        }
        if let Some(v) = table_get(n, "EnableMultitenancy").and_then(|v| v.as_bool()) {
            c.enable_multitenancy = v;
        }
        if let Some(toml::Value::Table(p)) = table_get(n, "P2P") {
            apply_p2p_table(file, &text, "Node.P2P", p, &mut c.p2p, &mut set_bootstrap, &mut set_bootstrap_v5)?;
        }
        // Quorum: Go decodes `QP2P *p2p.Config` (a new, zero valued config) when the file has the section;
        // `set_qlight_config` then applies the qlight flags over it, as `SetNodeConfig` does in Go.
        if let Some(toml::Value::Table(p)) = table_get(n, "QP2P") {
            let mut q = quorum_p2p::server::Config::default();
            let (mut unused, mut unused_v5) = (false, false);
            apply_p2p_table(file, &text, "Node.QP2P", p, &mut q, &mut unused, &mut unused_v5)?;
            c.qp2p = Some(q);
        }
    }
    if let Some(toml::Value::Table(m)) = table_get(root, "Metrics") {
        let c = &mut cfg.metrics;
        if let Some(v) = table_get(m, "Enabled").and_then(|v| v.as_bool()) {
            c.enabled = v;
        }
        if let Some(v) = table_get(m, "EnabledExpensive").and_then(|v| v.as_bool()) {
            c.enabled_expensive = v;
        }
        if let Some(v) = table_get(m, "HTTP").and_then(|v| v.as_str()) {
            c.http = v.to_string();
        }
        if let Some(v) = table_get(m, "Port").and_then(|v| v.as_integer()) {
            c.port = v;
        }
        if let Some(v) = table_get(m, "EnableInfluxDB").and_then(|v| v.as_bool()) {
            c.enable_influxdb = v;
        }
        for (k, dst) in [
            ("InfluxDBEndpoint", &mut c.influxdb_endpoint),
            ("InfluxDBDatabase", &mut c.influxdb_database),
            ("InfluxDBUsername", &mut c.influxdb_username),
            ("InfluxDBPassword", &mut c.influxdb_password),
            ("InfluxDBTags", &mut c.influxdb_tags),
        ] {
            if let Some(v) = table_get(m, k).and_then(|v| v.as_str()) {
                *dst = v.to_string();
            }
        }
    }
    cfg.bootstrap_set = set_bootstrap;
    cfg.bootstrap_v5_set = set_bootstrap_v5;
    for l in crate::dumpconfig::unused_settings(cfg) {
        log::warn!("Config file setting is kept for dumpconfig but not used by this node: {} (in {})", l, file);
    }
    warn_unused_keys(file, root);
    Ok(())
}

/// The keys Go's decoder accepts in each table (lower case): the fields of `gen_config.go`, `node.Config`,
/// `p2p.Config`, `metrics.Config` ... A key that is not here is an error in Go (`field ... is not defined`);
/// this node logs it and goes on.
const KNOWN_KEYS: &[(&str, &[&str])] = &[
    ("", &["eth", "node", "ethstats", "metrics"]),
    (
        "Eth",
        &[
            "genesis", "networkid", "syncmode", "ethdiscoveryurls", "snapdiscoveryurls", "nopruning", "noprefetch", "txlookuplimit", "lightserv", "lightingress", "lightegress",
            "lightpeers", "lightnoprune", "lightnosyncserve", "syncfromcheckpoint", "ultralightservers", "ultralightfraction", "ultralightonlyannounce", "databasecache",
            "databasefreezer", "triecleancache", "triecleancachejournal", "triecleancacherejournal", "triedirtycache", "trietimeout", "snapshotcache", "preimages", "miner",
            "ethash", "txpool", "gpo", "enablepreimagerecording", "raftmode", "enablenodepermission", "istanbul", "ewasminterpreter", "evminterpreter", "rpcgascap", "rpctxfeecap",
            "checkpoint", "checkpointoracle", "overrideberlin", "evmcalltimeout",
        ],
    ),
    ("Eth.Miner", &["etherbase", "notify", "notifyfull", "extradata", "gasfloor", "gasceil", "gasprice", "recommit", "noverify", "allowedfutureblocktime"]),
    ("Eth.Ethash", &["cachedir", "cachesinmem", "cachesondisk", "cacheslockmmap", "datasetdir", "datasetsinmem", "datasetsondisk", "datasetslockmmap", "powmode", "notifyfull"]),
    ("Eth.TxPool", &["locals", "nolocals", "journal", "rejournal", "pricelimit", "pricebump", "accountslots", "globalslots", "accountqueue", "globalqueue", "lifetime"]),
    ("Eth.GPO", &["blocks", "percentile", "default", "maxprice"]),
    (
        "Eth.Istanbul",
        &[
            "requesttimeout", "blockperiod", "emptyblockperiod", "proposerpolicy", "epoch", "ceil2nby3block", "allowedfutureblocktime", "testqbftblock", "beneficiarymode", "blockreward",
            "miningbeneficiary", "validatorcontract", "validators", "validatorselectionmode", "maxrequesttimeoutseconds", "transitions",
        ],
    ),
    (
        "Node",
        &[
            "userident", "datadir", "raftlogdir", "p2p", "qp2p", "keystoredir", "externalsigner", "uselightweightkdf", "insecureunlockallowed", "nousb", "usb", "smartcarddaemonpath",
            "ipcpath", "httphost", "httpport", "httpcors", "httpvirtualhosts", "httpmodules", "httptimeouts", "httppathprefix", "wshost", "wsport", "wspathprefix", "wsorigins",
            "wsmodules", "wsexposeall", "graphqlcors", "graphqlvirtualhosts", "logger", "allowunprotectedtxs", "plugins", "enablenodepermission", "enablemultitenancy",
        ],
    ),
    (
        "Node.P2P",
        &[
            "maxpeers", "maxpendingpeers", "dialratio", "nodiscovery", "discoveryv5", "bootstrapnodes", "bootstrapnodesv5", "staticnodes", "trustednodes", "netrestrict", "nodedatabase",
            "listenaddr", "nat", "nodial", "enablemsgevents", "enablenodepermission", "datadir", "logger",
        ],
    ),
    (
        "Node.QP2P",
        &[
            "maxpeers", "maxpendingpeers", "dialratio", "nodiscovery", "discoveryv5", "bootstrapnodes", "bootstrapnodesv5", "staticnodes", "trustednodes", "netrestrict", "nodedatabase",
            "listenaddr", "nat", "nodial", "enablemsgevents", "enablenodepermission", "datadir", "logger",
        ],
    ),
    ("Node.HTTPTimeouts", &["readtimeout", "writetimeout", "idletimeout"]),
    ("Ethstats", &["url"]),
    (
        "Metrics",
        &["enabled", "enabledexpensive", "http", "port", "enableinfluxdb", "influxdbendpoint", "influxdbdatabase", "influxdbusername", "influxdbpassword", "influxdbtags"],
    ),
];

/// Logs the keys that Go would reject and the settings of the file that this node does not use.
fn warn_unused_keys(file: &str, root: &toml::value::Table) {
    fn walk(file: &str, path: &str, t: &toml::value::Table) {
        let known = KNOWN_KEYS.iter().find(|(p, _)| *p == path).map(|(_, k)| *k);
        for (k, v) in t {
            let full = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
            match known {
                Some(keys) if keys.contains(&k.to_ascii_lowercase().as_str()) => {
                    if let toml::Value::Table(sub) = v {
                        // the sub table is checked against its own list
                        let canon = KNOWN_KEYS.iter().find(|(p, _)| p.eq_ignore_ascii_case(&full)).map(|(p, _)| *p);
                        if let Some(c) = canon {
                            walk(file, c, sub);
                        }
                    }
                }
                _ => log::warn!("Ignoring unsupported key {} in config file {} (Go rejects it)", full, file),
            }
        }
    }
    walk(file, "", root);
}

pub use crate::dumpconfig::dump_config;

/// Go's TOML encoder writes floats as `strconv.FormatFloat(v, 'e', -1, 64)`: `1e+00`, `2.5e-01`.
pub fn go_float(v: f64) -> String {
    let t = format!("{:e}", v);
    match t.split_once('e') {
        Some((m, exp)) => {
            let exp: i32 = exp.parse().unwrap_or(0);
            format!("{}e{}{:02}", m, if exp < 0 { '-' } else { '+' }, exp.abs())
        }
        None => t,
    }
}
