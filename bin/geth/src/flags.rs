//! The command line of `geth`. Flag names are Go's (`cmd/utils/flags.go`, `cmd/geth/main.go`);
//! a flag that is not given stays `None`, which is Go's `ctx.GlobalIsSet(...) == false`.
//! The help texts are free-form.

use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug, Default)]
#[command(name = "geth", about = "GoQuorum command line interface (Rust port)", disable_version_flag = true, args_override_self = true)]
pub struct Cli {
    #[command(flatten)]
    pub flags: Flags,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Bootstrap and initialize a new genesis block
    Init {
        /// path of the genesis json file
        args: Vec<String>,
    },
    /// Manage accounts
    Account {
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// Import a blockchain file
    Import {
        /// RLP blockchain files
        args: Vec<String>,
    },
    /// Export blockchain into file
    Export {
        /// `<filename> [<blockNumFirst> <blockNumLast>]`
        args: Vec<String>,
    },
    /// Print version numbers
    Version,
    /// Show configuration values in TOML
    Dumpconfig {
        /// the file to write (Go: `ctx.Args().Get(0)`)
        args: Vec<String>,
    },
    /// Remove blockchain and state databases
    Removedb,
}

#[derive(Subcommand, Debug)]
pub enum AccountCmd {
    /// Print summary of existing accounts
    List,
    /// Create a new account
    New,
    /// Import a private key into a new account
    Import { args: Vec<String> },
    /// Update an existing account
    Update { args: Vec<String> },
    /// `geth wallet import`: import an Ethereum presale wallet
    WalletImport { args: Vec<String> },
}

#[derive(Args, Debug, Default, Clone)]
pub struct Flags {
    // ---- account / node
    #[arg(long)]
    pub datadir: Option<String>,
    #[arg(long = "datadir.ancient")]
    pub datadir_ancient: Option<String>,
    #[arg(long)]
    pub raftlogdir: Option<String>,
    #[arg(long)]
    pub keystore: Option<String>,
    #[arg(long)]
    pub config: Option<String>,
    #[arg(long)]
    pub identity: Option<String>,
    #[arg(long)]
    pub networkid: Option<u64>,
    #[arg(long)]
    pub syncmode: Option<String>,
    #[arg(long)]
    pub gcmode: Option<String>,
    #[arg(long)]
    pub txlookuplimit: Option<u64>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub snapshot: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub lightkdf: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub nousb: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub usb: Option<bool>,
    #[arg(long)]
    pub unlock: Option<String>,
    #[arg(long)]
    pub password: Option<String>,
    #[arg(long = "allow-insecure-unlock", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub allow_insecure_unlock: Option<bool>,
    #[arg(long)]
    pub nodekey: Option<String>,
    #[arg(long)]
    pub nodekeyhex: Option<String>,
    // ---- p2p
    #[arg(long)]
    pub port: Option<u16>,
    #[arg(long)]
    pub maxpeers: Option<usize>,
    #[arg(long)]
    pub maxpendpeers: Option<usize>,
    #[arg(long)]
    pub bootnodes: Option<String>,
    #[arg(long)]
    pub nat: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub nodiscover: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub v5disc: Option<bool>,
    #[arg(long)]
    pub netrestrict: Option<String>,
    // ---- rpc
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub http: Option<bool>,
    #[arg(long = "http.addr")]
    pub http_addr: Option<String>,
    #[arg(long = "http.port")]
    pub http_port: Option<i64>,
    #[arg(long = "http.corsdomain")]
    pub http_corsdomain: Option<String>,
    #[arg(long = "http.vhosts")]
    pub http_vhosts: Option<String>,
    #[arg(long = "http.api")]
    pub http_api: Option<String>,
    #[arg(long = "http.rpcprefix")]
    pub http_rpcprefix: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub ws: Option<bool>,
    #[arg(long = "ws.addr")]
    pub ws_addr: Option<String>,
    #[arg(long = "ws.port")]
    pub ws_port: Option<i64>,
    #[arg(long = "ws.api")]
    pub ws_api: Option<String>,
    #[arg(long = "ws.origins")]
    pub ws_origins: Option<String>,
    #[arg(long = "ws.rpcprefix")]
    pub ws_rpcprefix: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub ipcdisable: Option<bool>,
    #[arg(long)]
    pub ipcpath: Option<String>,
    #[arg(long = "rpc.gascap")]
    pub rpc_gascap: Option<u64>,
    #[arg(long = "rpc.txfeecap")]
    pub rpc_txfeecap: Option<f64>,
    #[arg(long = "rpc.allow-unprotected-txs", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub rpc_allow_unprotected_txs: Option<bool>,
    #[arg(long = "vm.calltimeout")]
    pub vm_calltimeout: Option<u64>,
    // ---- cache
    #[arg(long)]
    pub cache: Option<usize>,
    #[arg(long = "cache.database")]
    pub cache_database: Option<usize>,
    #[arg(long = "cache.trie")]
    pub cache_trie: Option<usize>,
    #[arg(long = "cache.trie.journal")]
    pub cache_trie_journal: Option<String>,
    #[arg(long = "cache.trie.rejournal")]
    pub cache_trie_rejournal: Option<String>,
    #[arg(long = "cache.gc")]
    pub cache_gc: Option<usize>,
    #[arg(long = "cache.snapshot")]
    pub cache_snapshot: Option<usize>,
    #[arg(long = "cache.noprefetch", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub cache_noprefetch: Option<bool>,
    #[arg(long = "cache.preimages", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub cache_preimages: Option<bool>,
    // ---- txpool
    #[arg(long = "txpool.locals")]
    pub txpool_locals: Option<String>,
    #[arg(long = "txpool.nolocals", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub txpool_nolocals: Option<bool>,
    #[arg(long = "txpool.journal")]
    pub txpool_journal: Option<String>,
    #[arg(long = "txpool.rejournal")]
    pub txpool_rejournal: Option<String>,
    #[arg(long = "txpool.pricelimit")]
    pub txpool_pricelimit: Option<u64>,
    #[arg(long = "txpool.pricebump")]
    pub txpool_pricebump: Option<u64>,
    #[arg(long = "txpool.accountslots")]
    pub txpool_accountslots: Option<u64>,
    #[arg(long = "txpool.globalslots")]
    pub txpool_globalslots: Option<u64>,
    #[arg(long = "txpool.accountqueue")]
    pub txpool_accountqueue: Option<u64>,
    #[arg(long = "txpool.globalqueue")]
    pub txpool_globalqueue: Option<u64>,
    #[arg(long = "txpool.lifetime")]
    pub txpool_lifetime: Option<String>,
    // ---- gas price oracle
    #[arg(long = "gpo.blocks")]
    pub gpo_blocks: Option<usize>,
    #[arg(long = "gpo.percentile")]
    pub gpo_percentile: Option<usize>,
    #[arg(long = "gpo.maxprice")]
    pub gpo_maxprice: Option<i64>,
    // ---- mining
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub mine: Option<bool>,
    #[arg(long = "miner.threads")]
    pub miner_threads: Option<i64>,
    #[arg(long = "miner.etherbase")]
    pub miner_etherbase: Option<String>,
    #[arg(long = "miner.gasprice")]
    pub miner_gasprice: Option<String>,
    #[arg(long = "miner.gastarget")]
    pub miner_gastarget: Option<u64>,
    #[arg(long = "miner.gaslimit")]
    pub miner_gaslimit: Option<u64>,
    #[arg(long = "miner.recommit")]
    pub miner_recommit: Option<String>,
    #[arg(long = "miner.extradata")]
    pub miner_extradata: Option<String>,
    #[arg(long = "miner.noverify", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub miner_noverify: Option<bool>,
    // ---- quorum
    #[arg(long)]
    pub immutabilitythreshold: Option<i64>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub emitcheckpoints: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub raft: Option<bool>,
    #[arg(long)]
    pub raftblocktime: Option<u64>,
    #[arg(long)]
    pub raftjoinexisting: Option<i64>,
    #[arg(long)]
    pub raftport: Option<u16>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub raftdnsenable: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub permissioned: Option<bool>,
    #[arg(long)]
    pub allowedfutureblocktime: Option<u64>,
    #[arg(long = "istanbul.requesttimeout")]
    pub istanbul_requesttimeout: Option<u64>,
    #[arg(long = "qlight.server", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_server: Option<bool>,
    #[arg(long = "qlight.server.p2p.port")]
    pub qlight_server_p2p_port: Option<i64>,
    #[arg(long = "qlight.server.p2p.maxpeers")]
    pub qlight_server_p2p_maxpeers: Option<i64>,
    #[arg(long = "qlight.server.p2p.netrestrict")]
    pub qlight_server_p2p_netrestrict: Option<String>,
    #[arg(long = "qlight.server.p2p.permissioning", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_server_p2p_permissioning: Option<bool>,
    #[arg(long = "qlight.server.p2p.permissioning.prefix")]
    pub qlight_server_p2p_permissioning_prefix: Option<String>,
    #[arg(long = "qlight.client", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_client: Option<bool>,
    #[arg(long = "qlight.client.psi")]
    pub qlight_client_psi: Option<String>,
    #[arg(long = "qlight.client.token.enabled", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_client_token_enabled: Option<bool>,
    #[arg(long = "qlight.client.token.value")]
    pub qlight_client_token_value: Option<String>,
    #[arg(long = "qlight.client.token.management")]
    pub qlight_client_token_management: Option<String>,
    #[arg(long = "qlight.client.rpc.tls", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_client_rpc_tls: Option<bool>,
    #[arg(long = "qlight.client.rpc.tls.insecureskipverify", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_client_rpc_tls_insecureskipverify: Option<bool>,
    #[arg(long = "qlight.client.rpc.tls.cacert")]
    pub qlight_client_rpc_tls_cacert: Option<String>,
    #[arg(long = "qlight.client.rpc.tls.cert")]
    pub qlight_client_rpc_tls_cert: Option<String>,
    #[arg(long = "qlight.client.rpc.tls.key")]
    pub qlight_client_rpc_tls_key: Option<String>,
    #[arg(long = "qlight.client.serverNode")]
    pub qlight_client_servernode: Option<String>,
    #[arg(long = "qlight.client.serverNodeRPC")]
    pub qlight_client_servernoderpc: Option<String>,
    #[arg(long = "qlight.tls", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub qlight_tls: Option<bool>,
    #[arg(long = "qlight.tls.cert")]
    pub qlight_tls_cert: Option<String>,
    #[arg(long = "qlight.tls.key")]
    pub qlight_tls_key: Option<String>,
    #[arg(long = "qlight.tls.cacerts")]
    pub qlight_tls_cacerts: Option<String>,
    #[arg(long = "qlight.tls.clientauth")]
    pub qlight_tls_clientauth: Option<i64>,
    #[arg(long = "qlight.tls.ciphersuites")]
    pub qlight_tls_ciphersuites: Option<String>,
    #[arg(long = "istanbul.blockperiod")]
    pub istanbul_blockperiod: Option<u64>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub multitenancy: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub revertreason: Option<bool>,
    #[arg(long = "privatetriecache.enable", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub privatetriecache_enable: Option<bool>,
    #[arg(long = "privacymarker.enable", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub privacymarker_enable: Option<bool>,
    #[arg(long = "ptm.socket")]
    pub ptm_socket: Option<String>,
    #[arg(long = "ptm.url")]
    pub ptm_url: Option<String>,
    #[arg(long = "ptm.timeout")]
    pub ptm_timeout: Option<u64>,
    #[arg(long = "ptm.dialtimeout")]
    pub ptm_dialtimeout: Option<u64>,
    #[arg(long = "ptm.http.idletimeout")]
    pub ptm_http_idletimeout: Option<u64>,
    #[arg(long = "ptm.http.writebuffersize")]
    pub ptm_http_writebuffersize: Option<i64>,
    #[arg(long = "ptm.http.readbuffersize")]
    pub ptm_http_readbuffersize: Option<i64>,
    #[arg(long = "ptm.tls.mode")]
    pub ptm_tls_mode: Option<String>,
    #[arg(long = "ptm.tls.rootca")]
    pub ptm_tls_rootca: Option<String>,
    #[arg(long = "ptm.tls.clientcert")]
    pub ptm_tls_clientcert: Option<String>,
    #[arg(long = "ptm.tls.clientkey")]
    pub ptm_tls_clientkey: Option<String>,
    #[arg(long = "ptm.tls.insecureskipverify", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub ptm_tls_insecureskipverify: Option<bool>,
    // ---- logging / misc
    #[arg(long)]
    pub verbosity: Option<i64>,
    #[arg(long)]
    pub vmodule: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub exitwhensynced: Option<bool>,
    // ---- metrics (cmd/utils/flags.go) and profiling (internal/debug/flags.go)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub metrics: Option<bool>,
    #[arg(long = "metrics.expensive", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub metrics_expensive: Option<bool>,
    #[arg(long = "metrics.addr")]
    pub metrics_addr: Option<String>,
    #[arg(long = "metrics.port")]
    pub metrics_port: Option<i64>,
    #[arg(long = "metrics.influxdb", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub metrics_influxdb: Option<bool>,
    #[arg(long = "metrics.influxdb.endpoint")]
    pub metrics_influxdb_endpoint: Option<String>,
    #[arg(long = "metrics.influxdb.database")]
    pub metrics_influxdb_database: Option<String>,
    #[arg(long = "metrics.influxdb.username")]
    pub metrics_influxdb_username: Option<String>,
    #[arg(long = "metrics.influxdb.password")]
    pub metrics_influxdb_password: Option<String>,
    #[arg(long = "metrics.influxdb.tags")]
    pub metrics_influxdb_tags: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub pprof: Option<bool>,
    #[arg(long = "pprof.addr")]
    pub pprof_addr: Option<String>,
    #[arg(long = "pprof.port")]
    pub pprof_port: Option<i64>,
    #[arg(long = "pprof.memprofilerate")]
    pub pprof_memprofilerate: Option<i64>,
    #[arg(long = "pprof.blockprofilerate")]
    pub pprof_blockprofilerate: Option<i64>,
    #[arg(long = "pprof.cpuprofile")]
    pub pprof_cpuprofile: Option<String>,
    #[arg(long)]
    pub trace: Option<String>,
    // deprecated spellings of the profiling flags (cmd/utils/flags_legacy.go / internal/debug)
    #[arg(long)]
    pub pprofport: Option<i64>,
    #[arg(long)]
    pub pprofaddr: Option<String>,
    #[arg(long)]
    pub memprofilerate: Option<i64>,
    #[arg(long)]
    pub blockprofilerate: Option<i64>,
    #[arg(long)]
    pub cpuprofile: Option<String>,
}

/// Go's flag package accepts `-flag` as well as `--flag`; clap needs the double dash.
pub fn normalize_args<I: IntoIterator<Item = String>>(args: I) -> Vec<String> {
    let mut out = Vec::new();
    for (i, a) in args.into_iter().enumerate() {
        let single_long = i > 0 && a.starts_with('-') && !a.starts_with("--") && a.len() > 2 && a.as_bytes()[1].is_ascii_alphabetic();
        if single_long {
            out.push(format!("-{a}"));
        } else {
            out.push(a);
        }
    }
    out
}
