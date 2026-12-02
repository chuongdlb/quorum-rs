//! Go `dumpConfig` (cmd/geth/config.go): the whole `gethConfig` as TOML, in the layout of the naoina
//! encoder with the `gen_config.go` field lists and `toml:",omitempty"` rules of Go 24.4.1, so that the
//! file `geth dumpconfig` writes is read by Go's `--config` and the file Go writes is read by this node.
//!
//! * What this node honours is taken from the typed configuration (file, then flags, as in Go).
//! * What Go has and this node does not use (the ethash and light client settings, the interpreters, the
//!   unused istanbul options ...) is the value of the config file when it has one, else Go's default, so
//!   that the file survives the round trip; [`unused_settings`] lists the ones of a file that differ from the default
//!   (they are logged when the file is read).
//!
//! Known gaps: `Eth.Genesis` is never dumped (Go does not either), `Checkpoint`, `CheckpointOracle`,
//! `OverrideBerlin` and `Node.Plugins` are not dumped, the qlight settings are not part of the file in Go
//! either (`QuorumLightServer` / `QuorumLightClient` have no `gen_config` entry).

use crate::config::GethConfig;
use quorum_common::math::go_quote;
use std::fmt::Write;

/// Reads `a.b.c` from the decoded config file (keys are case insensitive).
fn raw<'a>(cfg: &'a GethConfig, path: &str) -> Option<&'a toml::Value> {
    let mut t = &cfg.raw;
    let parts: Vec<&str> = path.split('.').collect();
    for (i, p) in parts.iter().enumerate() {
        let (_, v) = t.iter().find(|(k, _)| k.eq_ignore_ascii_case(p))?;
        if i + 1 == parts.len() {
            return Some(v);
        }
        t = v.as_table()?;
    }
    None
}

/// The TOML text Go writes for a decoded value.
fn text(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => go_quote(s),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Float(f) => crate::config::go_float(*f),
        toml::Value::Array(a) => format!("[{}]", a.iter().map(text).collect::<Vec<_>>().join(", ")),
        toml::Value::Datetime(d) => d.to_string(),
        toml::Value::Table(t) => format!("{{{}}}", t.iter().map(|(k, v)| format!("{k} = {}", text(v))).collect::<Vec<_>>().join(", ")),
    }
}

fn list(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| go_quote(s)).collect::<Vec<_>>().join(", "))
}

struct W {
    out: String,
}

impl W {
    fn table(&mut self, name: &str) {
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        let _ = writeln!(self.out, "[{name}]");
    }
    fn kv(&mut self, k: &str, v: impl AsRef<str>) {
        let _ = writeln!(self.out, "{k} = {}", v.as_ref());
    }
    /// `omitempty`: left out when the text is the zero value.
    fn kv_omit(&mut self, k: &str, v: impl AsRef<str>, zero: &str) {
        if v.as_ref() != zero {
            self.kv(k, v);
        }
    }
    /// A setting this node does not use: the file's value, or Go's default.
    fn pt(&mut self, cfg: &GethConfig, path: &str, key: &str, default: impl AsRef<str>) {
        let v = raw(cfg, path).map(text).unwrap_or_else(|| default.as_ref().to_string());
        self.kv(key, v);
    }
    fn pt_omit(&mut self, cfg: &GethConfig, path: &str, key: &str, default: &str, zero: &str) {
        let v = raw(cfg, path).map(text).unwrap_or_else(|| default.to_string());
        self.kv_omit(key, v, zero);
    }
}

fn ns(d: std::time::Duration) -> String {
    d.as_nanos().to_string()
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// Go `ethash.DefaultConfig.DatasetDir`.
fn default_dataset_dir() -> String {
    let h = home();
    if cfg!(target_os = "macos") {
        format!("{h}/Library/Ethash")
    } else {
        format!("{h}/.ethash")
    }
}

/// `SetDNSDiscoveryDefaults` for the default network.
fn dns_defaults(cfg: &GethConfig) -> Vec<String> {
    if cfg.eth.network_id != 1 {
        return vec![];
    }
    let protocol = if cfg.eth.sync_mode == "light" { "les" } else { "all" };
    let url = quorum_params::known_dns_network(&quorum_params::MAINNET_GENESIS_HASH, protocol);
    if url.is_empty() {
        vec![]
    } else {
        vec![url]
    }
}

fn str_list_of(v: Option<&toml::Value>) -> Option<Vec<String>> {
    v.and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
}

fn addr_hex(a: &quorum_common::Address) -> String {
    format!("0x{}", hex::encode(a.as_bytes()))
}

/// `[Node.P2P]` / `[Node.QP2P]`: Go `p2p.Config`.
fn p2p_table(w: &mut W, name: &str, p: &quorum_p2p::server::Config) {
    w.table(name);
    w.kv("MaxPeers", p.max_peers.to_string());
    w.kv_omit("MaxPendingPeers", p.max_pending_peers.to_string(), "0");
    w.kv_omit("DialRatio", p.dial_ratio.to_string(), "0");
    w.kv("NoDiscovery", p.no_discovery.to_string());
    w.kv_omit("DiscoveryV5", p.discovery_v5.to_string(), "false");
    let nodes = |v: &Vec<quorum_p2p::enode::Node>| format!("[{}]", v.iter().map(|n| go_quote(&n.to_string())).collect::<Vec<_>>().join(", "));
    w.kv("BootstrapNodes", nodes(&p.bootstrap_nodes));
    if !p.bootstrap_nodes_v5.is_empty() {
        w.kv("BootstrapNodesV5", nodes(&p.bootstrap_nodes_v5));
    }
    w.kv("StaticNodes", nodes(&p.static_nodes));
    w.kv("TrustedNodes", nodes(&p.trusted_nodes));
    if let Some(nl) = &p.net_restrict {
        let l = nl.marshal_toml();
        if !l.is_empty() {
            w.kv("NetRestrict", list(&l));
        }
    }
    w.kv_omit("NodeDatabase", go_quote(&p.node_database), "\"\"");
    w.kv("ListenAddr", go_quote(&p.listen_addr));
    // `nat.Interface`: only `ExtIP` (a `net.IP`, written as its 16 bytes) has anything to write
    if let Some(n) = &p.nat {
        if n.is_ext_ip() {
            if let Ok(ip) = n.external_ip() {
                let b: [u8; 16] = match ip {
                    std::net::IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
                    std::net::IpAddr::V6(v6) => v6.octets(),
                };
                w.kv("NAT", format!("[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ")));
            }
        }
    }
    w.kv_omit("NoDial", p.no_dial.to_string(), "false");
    w.kv("EnableMsgEvents", p.enable_msg_events.to_string());
    w.kv_omit("EnableNodePermission", p.enable_node_permission.to_string(), "false");
    w.kv_omit("DataDir", go_quote(&p.data_dir), "\"\"");
}

/// The settings of the config file this node does not use and whose value is not Go's default.
pub fn unused_settings(cfg: &GethConfig) -> Vec<String> {
    let default = GethConfig::new();
    let (mine, theirs) = (dump_config(cfg), dump_config(&default));
    let theirs: std::collections::HashSet<&str> = theirs.lines().collect();
    let mut table = String::new();
    let mut out = vec![];
    // only the keys of the passthrough fields are of interest
    const UNUSED: &[&str] = &[
        "Eth.EthDiscoveryURLs", "Eth.SnapDiscoveryURLs", "Eth.LightServ", "Eth.LightIngress", "Eth.LightEgress", "Eth.LightPeers", "Eth.LightNoPrune", "Eth.LightNoSyncServe",
        "Eth.SyncFromCheckpoint", "Eth.UltraLightServers", "Eth.UltraLightFraction", "Eth.UltraLightOnlyAnnounce", "Eth.EnablePreimageRecording", "Eth.EnableNodePermission",
        "Eth.EWASMInterpreter", "Eth.EVMInterpreter", "Eth.Miner.Notify", "Eth.Miner.NotifyFull", "Eth.Ethash.*", "Eth.Istanbul.*", "Ethstats.*",
    ];
    for line in mine.lines() {
        if line.starts_with('[') {
            table = line.trim_matches(|c| c == '[' || c == ']').to_string();
            continue;
        }
        let Some((k, _)) = line.split_once(" = ") else { continue };
        let full = if table.is_empty() { k.to_string() } else { format!("{table}.{k}") };
        let covered = UNUSED.iter().any(|u| match u.strip_suffix(".*") {
            Some(prefix) => full.starts_with(&format!("{prefix}.")) && !matches!(full.as_str(), "Eth.Istanbul.RequestTimeout" | "Eth.Istanbul.BlockPeriod"),
            None => *u == full,
        });
        if covered && !theirs.contains(line) {
            out.push(line.to_string());
        }
    }
    out
}

/// Go `dumpConfig` without the genesis comment.
pub fn dump_config(cfg: &GethConfig) -> String {
    let (e, n) = (&cfg.eth, &cfg.node);
    let mut w = W { out: String::new() };
    w.table("Eth");
    w.kv("NetworkId", e.network_id.to_string());
    w.kv("SyncMode", go_quote(&e.sync_mode));
    // `SetDNSDiscoveryDefaults`: the list of the file wins, the snap list follows the eth list when that one is defaulted
    let eth_urls = str_list_of(raw(cfg, "Eth.EthDiscoveryURLs"));
    let snap_urls = match (&eth_urls, str_list_of(raw(cfg, "Eth.SnapDiscoveryURLs"))) {
        (None, _) if !dns_defaults(cfg).is_empty() => dns_defaults(cfg),
        (_, Some(s)) => s,
        _ => vec![],
    };
    w.kv("EthDiscoveryURLs", list(&eth_urls.unwrap_or_else(|| dns_defaults(cfg))));
    w.kv("SnapDiscoveryURLs", list(&snap_urls));
    w.kv("NoPruning", e.no_pruning.to_string());
    w.kv("NoPrefetch", e.no_prefetch.to_string());
    w.kv_omit("TxLookupLimit", e.tx_lookup_limit.to_string(), "0");
    w.pt_omit(cfg, "Eth.LightServ", "LightServ", "0", "0");
    w.pt_omit(cfg, "Eth.LightIngress", "LightIngress", "0", "0");
    w.pt_omit(cfg, "Eth.LightEgress", "LightEgress", "0", "0");
    w.pt_omit(cfg, "Eth.LightPeers", "LightPeers", "100", "0");
    w.pt_omit(cfg, "Eth.LightNoPrune", "LightNoPrune", "false", "false");
    w.pt_omit(cfg, "Eth.LightNoSyncServe", "LightNoSyncServe", "false", "false");
    w.pt_omit(cfg, "Eth.SyncFromCheckpoint", "SyncFromCheckpoint", "false", "false");
    w.pt_omit(cfg, "Eth.UltraLightServers", "UltraLightServers", "[]", "[]");
    w.pt_omit(cfg, "Eth.UltraLightFraction", "UltraLightFraction", "75", "0");
    w.pt_omit(cfg, "Eth.UltraLightOnlyAnnounce", "UltraLightOnlyAnnounce", "false", "false");
    w.kv("DatabaseCache", e.database_cache.to_string());
    w.kv("DatabaseFreezer", go_quote(&e.database_freezer));
    w.kv("TrieCleanCache", e.trie_clean_cache.to_string());
    w.kv_omit("TrieCleanCacheJournal", go_quote(&e.trie_clean_cache_journal), "\"\"");
    w.kv_omit("TrieCleanCacheRejournal", ns(e.trie_clean_cache_rejournal), "0");
    w.kv("TrieDirtyCache", e.trie_dirty_cache.to_string());
    w.kv_omit("TrieTimeout", ns(e.trie_timeout), "0");
    w.kv("SnapshotCache", e.snapshot_cache.to_string());
    w.kv("Preimages", e.preimages.to_string());
    w.pt(cfg, "Eth.EnablePreimageRecording", "EnablePreimageRecording", "false");
    w.kv("RaftMode", e.raft_mode.to_string());
    w.pt(cfg, "Eth.EnableNodePermission", "EnableNodePermission", "false");
    w.pt(cfg, "Eth.EWASMInterpreter", "EWASMInterpreter", "\"\"");
    w.pt(cfg, "Eth.EVMInterpreter", "EVMInterpreter", "\"\"");
    w.kv_omit("RPCGasCap", e.rpc_gas_cap.to_string(), "0");
    w.kv_omit("RPCTxFeeCap", crate::config::go_float(e.rpc_tx_fee_cap), "0e+00");
    w.kv("EVMCallTimeOut", ns(e.evm_call_timeout));

    w.table("Eth.Miner");
    if let Some(a) = &e.etherbase {
        if *a != quorum_common::Address::default() {
            w.kv("Etherbase", go_quote(&addr_hex(a)));
        }
    }
    w.pt_omit(cfg, "Eth.Miner.Notify", "Notify", "[]", "[]");
    w.pt_omit(cfg, "Eth.Miner.NotifyFull", "NotifyFull", "false", "false");
    if !e.miner_extra_data.is_empty() {
        w.kv("ExtraData", go_quote(&format!("0x{}", hex::encode(&e.miner_extra_data))));
    }
    w.kv("GasFloor", e.miner_gas_floor.to_string());
    w.kv("GasCeil", e.miner_gas_ceil.to_string());
    w.kv("GasPrice", e.miner_gas_price.to_string());
    w.kv("Recommit", ns(e.miner_recommit));
    w.kv("Noverify", e.miner_noverify.to_string());
    w.kv("AllowedFutureBlockTime", e.allowed_future_block_time.to_string());

    w.table("Eth.Ethash");
    w.pt(cfg, "Eth.Ethash.CacheDir", "CacheDir", "\"ethash\"");
    w.pt(cfg, "Eth.Ethash.CachesInMem", "CachesInMem", "2");
    w.pt(cfg, "Eth.Ethash.CachesOnDisk", "CachesOnDisk", "3");
    w.pt(cfg, "Eth.Ethash.CachesLockMmap", "CachesLockMmap", "false");
    w.pt(cfg, "Eth.Ethash.DatasetDir", "DatasetDir", go_quote(&default_dataset_dir()));
    w.pt(cfg, "Eth.Ethash.DatasetsInMem", "DatasetsInMem", "1");
    w.pt(cfg, "Eth.Ethash.DatasetsOnDisk", "DatasetsOnDisk", "2");
    w.pt(cfg, "Eth.Ethash.DatasetsLockMmap", "DatasetsLockMmap", "false");
    w.pt(cfg, "Eth.Ethash.PowMode", "PowMode", "0");
    w.pt(cfg, "Eth.Ethash.NotifyFull", "NotifyFull", "false");

    let t = &e.tx_pool;
    w.table("Eth.TxPool");
    w.kv("Locals", list(&t.locals.iter().map(addr_hex).collect::<Vec<_>>()));
    w.kv("NoLocals", t.no_locals.to_string());
    w.kv("Journal", go_quote(&t.journal));
    w.kv("Rejournal", ns(t.rejournal));
    w.kv("PriceLimit", t.price_limit.to_string());
    w.kv("PriceBump", t.price_bump.to_string());
    w.kv("AccountSlots", t.account_slots.to_string());
    w.kv("GlobalSlots", t.global_slots.to_string());
    w.kv("AccountQueue", t.account_queue.to_string());
    w.kv("GlobalQueue", t.global_queue.to_string());
    w.kv("Lifetime", ns(t.lifetime));

    w.table("Eth.GPO");
    w.kv("Blocks", e.gpo.blocks.to_string());
    w.kv("Percentile", e.gpo.percentile.to_string());
    if let Some(d) = &e.gpo.default {
        w.kv("Default", d.to_string());
    }
    if let Some(m) = &e.gpo.max_price {
        w.kv("MaxPrice", m.to_string());
    }

    // istanbul.Config: the flags and the file set the two the node uses, the rest is the file's or the default
    w.table("Eth.Istanbul");
    w.kv_omit("RequestTimeout", e.istanbul_request_timeout.unwrap_or(10000).to_string(), "0");
    w.kv_omit("BlockPeriod", e.istanbul_block_period.unwrap_or(5).to_string(), "0");
    w.pt_omit(cfg, "Eth.Istanbul.EmptyBlockPeriod", "EmptyBlockPeriod", "0", "0");
    w.pt(cfg, "Eth.Istanbul.ProposerPolicy", "ProposerPolicy", go_quote("id = 0\n"));
    w.pt_omit(cfg, "Eth.Istanbul.Epoch", "Epoch", "30000", "0");
    w.pt(cfg, "Eth.Istanbul.Ceil2Nby3Block", "Ceil2Nby3Block", "0");
    w.pt_omit(cfg, "Eth.Istanbul.AllowedFutureBlockTime", "AllowedFutureBlockTime", "0", "0");
    w.pt(cfg, "Eth.Istanbul.TestQBFTBlock", "TestQBFTBlock", "0");
    for (k, zero) in [("BeneficiaryMode", ""), ("BlockReward", ""), ("MiningBeneficiary", "")] {
        if let Some(v) = raw(cfg, &format!("Eth.Istanbul.{k}")) {
            let _ = zero;
            w.kv(k, text(v));
        }
    }
    w.pt_omit(cfg, "Eth.Istanbul.ValidatorContract", "ValidatorContract", "\"0x0000000000000000000000000000000000000000\"", "\"0x0000000000000000000000000000000000000000\"");
    w.pt_omit(cfg, "Eth.Istanbul.Validators", "Validators", "[]", "[]");
    if let Some(v) = raw(cfg, "Eth.Istanbul.ValidatorSelectionMode") {
        w.kv("ValidatorSelectionMode", text(v));
    }
    w.pt_omit(cfg, "Eth.Istanbul.MaxRequestTimeoutSeconds", "MaxRequestTimeoutSeconds", "0", "0");
    let transitions = raw(cfg, "Eth.Istanbul.Transitions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if transitions.is_empty() {
        w.kv("Transitions", "[]");
    }
    for t in &transitions {
        if let Some(t) = t.as_table() {
            w.out.push_str("\n[[Eth.Istanbul.Transitions]]\n");
            for (k, v) in t {
                w.kv(k, text(v));
            }
        }
    }

    w.table("Node");
    w.kv_omit("UserIdent", go_quote(&n.user_ident), "\"\"");
    w.kv("DataDir", go_quote(&n.data_dir));
    w.kv("RaftLogDir", go_quote(&n.raft_log_dir));
    w.kv_omit("KeyStoreDir", go_quote(&n.key_store_dir), "\"\"");
    w.kv_omit("ExternalSigner", go_quote(&n.external_signer), "\"\"");
    w.kv_omit("UseLightweightKDF", n.use_lightweight_kdf.to_string(), "false");
    w.kv_omit("InsecureUnlockAllowed", n.insecure_unlock_allowed.to_string(), "false");
    w.kv_omit("NoUSB", n.no_usb.to_string(), "false");
    w.kv_omit("USB", n.usb.to_string(), "false");
    w.kv_omit("SmartCardDaemonPath", go_quote(&n.smart_card_daemon_path), "\"\"");
    w.kv("IPCPath", go_quote(&n.ipc_path));
    w.kv("HTTPHost", go_quote(&n.http_host));
    w.kv_omit("HTTPPort", n.http_port.to_string(), "0");
    w.kv_omit("HTTPCors", list(&n.http_cors), "[]");
    w.kv_omit("HTTPVirtualHosts", list(&n.http_virtual_hosts), "[]");
    w.kv("HTTPModules", list(&n.http_modules));
    w.kv_omit("HTTPPathPrefix", go_quote(&n.http_path_prefix), "\"\"");
    w.kv("WSHost", go_quote(&n.ws_host));
    w.kv_omit("WSPort", n.ws_port.to_string(), "0");
    w.kv_omit("WSPathPrefix", go_quote(&n.ws_path_prefix), "\"\"");
    w.kv_omit("WSOrigins", list(&n.ws_origins), "[]");
    w.kv("WSModules", list(&n.ws_modules));
    w.kv_omit("WSExposeAll", n.ws_expose_all.to_string(), "false");
    w.kv_omit("GraphQLCors", list(&n.graphql_cors), "[]");
    w.kv_omit("GraphQLVirtualHosts", list(&n.graphql_virtual_hosts), "[]");
    w.kv_omit("AllowUnprotectedTxs", n.allow_unprotected_txs.to_string(), "false");
    w.kv_omit("EnableNodePermission", n.enable_node_permission.to_string(), "false");
    w.kv_omit("EnableMultitenancy", n.enable_multitenancy.to_string(), "false");

    p2p_table(&mut w, "Node.P2P", &n.p2p);
    if let Some(q) = &n.qp2p {
        p2p_table(&mut w, "Node.QP2P", q);
    }
    w.table("Node.HTTPTimeouts");
    w.kv("ReadTimeout", ns(n.http_timeouts.read_timeout));
    w.kv("WriteTimeout", ns(n.http_timeouts.write_timeout));
    w.kv("IdleTimeout", ns(n.http_timeouts.idle_timeout));

    if let Some(u) = raw(cfg, "Ethstats.URL").and_then(|v| v.as_str()) {
        if !u.is_empty() {
            w.table("Ethstats");
            w.kv("URL", go_quote(u));
        }
    }

    let m = &cfg.metrics;
    w.table("Metrics");
    w.kv_omit("Enabled", m.enabled.to_string(), "false");
    w.kv_omit("EnabledExpensive", m.enabled_expensive.to_string(), "false");
    w.kv_omit("HTTP", go_quote(&m.http), "\"\"");
    w.kv_omit("Port", m.port.to_string(), "0");
    w.kv_omit("EnableInfluxDB", m.enable_influxdb.to_string(), "false");
    w.kv_omit("InfluxDBEndpoint", go_quote(&m.influxdb_endpoint), "\"\"");
    w.kv_omit("InfluxDBDatabase", go_quote(&m.influxdb_database), "\"\"");
    w.kv_omit("InfluxDBUsername", go_quote(&m.influxdb_username), "\"\"");
    w.kv_omit("InfluxDBPassword", go_quote(&m.influxdb_password), "\"\"");
    w.kv_omit("InfluxDBTags", go_quote(&m.influxdb_tags), "\"\"");
    w.out
}
