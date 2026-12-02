//! Port of `node/config.go`.

use crate::defaults::{DEFAULT_HTTP_HOST, DEFAULT_HTTP_PORT, DEFAULT_WS_HOST, DEFAULT_WS_PORT};
use crate::errors::Error;
use crate::plugin::{self, Settings};
use quorum_accounts::keystore::{KeyStore, LIGHT_SCRYPT_N, LIGHT_SCRYPT_P, STANDARD_SCRYPT_N, STANDARD_SCRYPT_P};
use quorum_accounts::{external::ExternalBackend, manager::Manager, Backend};
use quorum_crypto::PrivateKey;
use quorum_p2p::datadir::{DataDir, DATADIR_DEFAULT_KEY_STORE};
use quorum_p2p::enode::Node as EnodeNode;
use quorum_rpc::http::{HttpTimeouts, DEFAULT_HTTP_TIMEOUTS};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Go `params.PERMISSION_MODEL_CONFIG`.
pub const PERMISSION_MODEL_CONFIG: &str = "permission-config.json";

/// A `bool` the config can warn through once; copies take the current value (Go copies the
/// struct).
#[derive(Default)]
pub struct WarnFlag(AtomicBool);

impl Clone for WarnFlag {
    fn clone(&self) -> WarnFlag {
        WarnFlag(AtomicBool::new(self.0.load(Ordering::SeqCst)))
    }
}

static WARN_LOCK: Mutex<()> = Mutex::new(());

/// Go `node.Config`: a small collection of configuration values to fine tune the P2P network
/// layer of a protocol stack.
#[derive(Clone)]
pub struct Config {
    /// Instance name of the node (`toml:"-"`). Must not contain `/`.
    pub name: String,
    pub user_ident: String,
    /// Program version (`toml:"-"`), used in the devp2p node identifier.
    pub version: String,
    pub data_dir: String,
    pub raft_log_dir: String,
    pub p2p: quorum_p2p::server::Config,
    /// Quorum
    pub qp2p: Option<quorum_p2p::server::Config>,
    pub key_store_dir: String,
    pub external_signer: String,
    pub use_lightweight_kdf: bool,
    pub insecure_unlock_allowed: bool,
    pub no_usb: bool,
    pub usb: bool,
    pub smart_card_daemon_path: String,
    pub ipc_path: String,
    pub http_host: String,
    pub http_port: i64,
    pub http_cors: Vec<String>,
    pub http_virtual_hosts: Vec<String>,
    pub http_modules: Vec<String>,
    pub http_timeouts: HttpTimeouts,
    pub http_path_prefix: String,
    pub ws_host: String,
    pub ws_port: i64,
    pub ws_path_prefix: String,
    pub ws_origins: Vec<String>,
    pub ws_modules: Vec<String>,
    pub ws_expose_all: bool,
    pub graphql_cors: Vec<String>,
    pub graphql_virtual_hosts: Vec<String>,
    pub allow_unprotected_txs: bool,
    /// Quorum
    pub plugins: Option<Settings>,
    pub enable_node_permission: bool,
    pub enable_multitenancy: bool,

    pub(crate) static_nodes_warning: WarnFlag,
    pub(crate) trusted_nodes_warning: WarnFlag,
    pub(crate) old_geth_resource_warning: WarnFlag,
}

impl Default for Config {
    /// The zero value of the Go struct (not [`crate::defaults::default_config`]).
    fn default() -> Config {
        Config {
            name: String::new(),
            user_ident: String::new(),
            version: String::new(),
            data_dir: String::new(),
            raft_log_dir: String::new(),
            p2p: Default::default(),
            qp2p: None,
            key_store_dir: String::new(),
            external_signer: String::new(),
            use_lightweight_kdf: false,
            insecure_unlock_allowed: false,
            no_usb: false,
            usb: false,
            smart_card_daemon_path: String::new(),
            ipc_path: String::new(),
            http_host: String::new(),
            http_port: 0,
            http_cors: vec![],
            http_virtual_hosts: vec![],
            http_modules: vec![],
            http_timeouts: HttpTimeouts { read_timeout: Default::default(), write_timeout: Default::default(), idle_timeout: Default::default() },
            http_path_prefix: String::new(),
            ws_host: String::new(),
            ws_port: 0,
            ws_path_prefix: String::new(),
            ws_origins: vec![],
            ws_modules: vec![],
            ws_expose_all: false,
            graphql_cors: vec![],
            graphql_virtual_hosts: vec![],
            allow_unprotected_txs: false,
            plugins: None,
            enable_node_permission: false,
            enable_multitenancy: false,
            static_nodes_warning: WarnFlag::default(),
            trusted_nodes_warning: WarnFlag::default(),
            old_geth_resource_warning: WarnFlag::default(),
        }
    }
}

/// The program name Go derives from `os.Args[0]` (`filepath.Base` without `.exe`).
fn progname() -> String {
    let arg0 = std::env::args().next().unwrap_or_default();
    let base = Path::new(&arg0).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// Go `runtime.GOOS`.
pub fn goos() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        std::env::consts::OS
    }
}

/// Go `runtime.GOARCH`.
pub fn goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        a => a,
    }
}

/// Stands in for `runtime.Version()` in the devp2p node name.
pub const RUNTIME_VERSION: &str = "rust";

impl Config {
    fn data(&self) -> DataDir {
        DataDir::new(&self.data_dir, &self.name_())
    }

    /// Go `IPCEndpoint`: resolves an IPC endpoint based on a configured value, taking into
    /// account the set data folders as well as the designated platform.
    pub fn ipc_endpoint(&self) -> String {
        // Short circuit if IPC has not been enabled
        if self.ipc_path.is_empty() {
            return String::new();
        }
        // Resolve names into the data directory full paths otherwise
        if Path::new(&self.ipc_path).file_name().map(|s| s.to_string_lossy() == self.ipc_path.as_str()).unwrap_or(false) && !self.ipc_path.contains('/') {
            if self.data_dir.is_empty() {
                return std::env::temp_dir().join(&self.ipc_path).to_string_lossy().into_owned();
            }
            return Path::new(&self.data_dir).join(&self.ipc_path).to_string_lossy().into_owned();
        }
        self.ipc_path.clone()
    }

    /// Go `NodeDB`: the path to the discovery node database.
    pub fn node_db(&self) -> String {
        if self.data_dir.is_empty() {
            return String::new(); // ephemeral
        }
        self.resolve_path("nodes")
    }

    /// Go `QNodeDB`.
    pub fn qnode_db(&self) -> String {
        if self.data_dir.is_empty() {
            return String::new(); // ephemeral
        }
        self.resolve_path("qnodes")
    }

    /// Go `HTTPEndpoint`.
    pub fn http_endpoint(&self) -> String {
        if self.http_host.is_empty() {
            return String::new();
        }
        format!("{}:{}", self.http_host, self.http_port)
    }

    /// Go `WSEndpoint`.
    pub fn ws_endpoint(&self) -> String {
        if self.ws_host.is_empty() {
            return String::new();
        }
        format!("{}:{}", self.ws_host, self.ws_port)
    }

    /// Go `ExtRPCEnabled`.
    pub fn ext_rpc_enabled(&self) -> bool {
        !self.http_host.is_empty() || !self.ws_host.is_empty()
    }

    /// Go `NodeName`: the devp2p node identifier.
    pub fn node_name(&self) -> String {
        let mut name = self.name_();
        // Backwards compatibility: previous versions used title-cased "Geth", keep that.
        if name == "geth" || name == "geth-testnet" {
            name = "Geth".to_string();
        }
        if !self.user_ident.is_empty() {
            name.push('/');
            name.push_str(&self.user_ident);
        }
        if !self.version.is_empty() {
            name.push_str("/v");
            name.push_str(&self.version);
        }
        name.push_str(&format!("/{}-{}", goos(), goarch()));
        name.push_str(&format!("/{}", RUNTIME_VERSION));
        name
    }

    /// Go `name()`: the instance name; panics (like Go) when it cannot be derived.
    pub fn name_(&self) -> String {
        if self.name.is_empty() {
            let p = progname();
            if p.is_empty() {
                panic!("empty executable name, set Config.Name");
            }
            return p;
        }
        self.name.clone()
    }

    /// Go `ResolvePath`: resolves path in the instance directory.
    pub fn resolve_path(&self, path: &str) -> String {
        let old_before = matches!(path, "chaindata" | "nodes") && self.name_() == "geth" && !Path::new(path).is_absolute() && !self.data_dir.is_empty();
        if old_before && quorum_common::path::file_exist(&Path::new(&self.data_dir).join(path).to_string_lossy()) {
            self.warn_once(&self.old_geth_resource_warning, &format!("Using deprecated resource file {}, please move this file to the 'geth' subdirectory of datadir.", Path::new(&self.data_dir).join(path).display()));
        }
        self.data().resolve_path(path).to_string_lossy().into_owned()
    }

    /// Go `instanceDir`.
    pub fn instance_dir(&self) -> String {
        if self.data_dir.is_empty() {
            return String::new();
        }
        Path::new(&self.data_dir).join(self.name_()).to_string_lossy().into_owned()
    }

    /// Go `NodeKey`: the currently configured private key of the node, checking first any
    /// manually set key, falling back to the one found in the configured data folder. If no key
    /// can be found, a new one is generated.
    pub fn node_key(&self) -> PrivateKey {
        // Use any specifically configured key.
        if let Some(k) = &self.p2p.private_key {
            return k.clone();
        }
        self.data().node_key()
    }

    /// Go `StaticNodes`: node enode URLs configured as static nodes.
    pub fn static_nodes(&self) -> Vec<EnodeNode> {
        let d = self.data();
        let path = d.resolve_path(quorum_p2p::datadir::DATADIR_STATIC_NODES);
        if !self.data_dir.is_empty() && path.exists() {
            self.warn_once(&self.static_nodes_warning, &format!("Found deprecated node list file {}, please use the TOML config file instead.", path.display()));
        }
        self.parse_persistent_nodes(&path)
    }

    /// Go `TrustedNodes`.
    pub fn trusted_nodes(&self) -> Vec<EnodeNode> {
        let d = self.data();
        let path = d.resolve_path(quorum_p2p::datadir::DATADIR_TRUSTED_NODES);
        if !self.data_dir.is_empty() && path.exists() {
            self.warn_once(&self.trusted_nodes_warning, &format!("Found deprecated node list file {}, please use the TOML config file instead.", path.display()));
        }
        self.parse_persistent_nodes(&path)
    }

    /// Go `parsePersistentNodes`: parses a list of discovery node URLs loaded from a .json file
    /// from within the data directory (the deprecation warning is emitted by the callers).
    fn parse_persistent_nodes(&self, path: &Path) -> Vec<EnodeNode> {
        // Short circuit if no node config is present
        if self.data_dir.is_empty() || std::fs::metadata(path).is_err() {
            return vec![];
        }
        // Load the nodes from the config file.
        let nodelist: Vec<String> = match quorum_common::test_utils::load_json(&path.to_string_lossy()) {
            Ok(l) => l,
            Err(e) => {
                log::error!("Can't load node list file: {}", e);
                return vec![];
            }
        };
        // Interpret the list as a discovery node array
        let mut nodes = vec![];
        for url in nodelist {
            if url.is_empty() {
                continue;
            }
            match EnodeNode::parse(quorum_p2p::enode::valid_schemes(), &url) {
                Ok(n) => nodes.push(n),
                Err(e) => log::error!("Node URL {}: {}\n", url, e),
            }
        }
        nodes
    }

    /// Go `AccountConfig`: the settings for scrypt and the key directory.
    pub fn account_config(&self) -> Result<(i32, i32, String), Error> {
        let (n, p) = if self.use_lightweight_kdf { (LIGHT_SCRYPT_N, LIGHT_SCRYPT_P) } else { (STANDARD_SCRYPT_N, STANDARD_SCRYPT_P) };
        let keydir = if Path::new(&self.key_store_dir).is_absolute() {
            self.key_store_dir.clone()
        } else if !self.data_dir.is_empty() {
            if self.key_store_dir.is_empty() {
                Path::new(&self.data_dir).join(DATADIR_DEFAULT_KEY_STORE).to_string_lossy().into_owned()
            } else {
                abs(&self.key_store_dir)?
            }
        } else if !self.key_store_dir.is_empty() {
            abs(&self.key_store_dir)?
        } else {
            String::new()
        };
        Ok((n, p, keydir))
    }

    /// Go `ResolvePluginBaseDir` (Quorum): makes sure the plugin base dir exists.
    pub fn resolve_plugin_base_dir(&mut self) -> Result<(), Error> {
        let data_dir = self.data_dir.clone();
        let Some(plugins) = &mut self.plugins else { return Ok(()) };
        let mut base_dir = plugins.base_dir.clone();
        if base_dir.is_empty() {
            base_dir = Path::new(&data_dir).join("plugins").to_string_lossy().into_owned();
        }
        if !quorum_common::path::file_exist(&base_dir) {
            create_dir_all_mode(Path::new(&base_dir), 0o755)?;
        }
        plugins.base_dir = abs(&base_dir)?;
        Ok(())
    }

    /// Go `IsPermissionEnabled` (Quorum): whether smart-contract-based permissioning is
    /// enabled by the presence of the permission config file.
    pub fn is_permission_enabled(&self) -> bool {
        let full = Path::new(&self.data_dir).join(PERMISSION_MODEL_CONFIG);
        if let Err(e) = std::fs::metadata(&full) {
            log::warn!("{} file is missing. Smart-contract-based permission service will be disabled error={}", PERMISSION_MODEL_CONFIG, format!("stat {}: {}", full.display(), crate::errors::go_io_error(&e)));
            return false;
        }
        true
    }

    fn warn_once(&self, w: &WarnFlag, msg: &str) {
        let _g = WARN_LOCK.lock().unwrap();
        if w.0.load(Ordering::SeqCst) {
            return;
        }
        log::warn!("{}", msg);
        w.0.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn abs(p: &str) -> Result<String, Error> {
    let path = Path::new(p);
    let joined: PathBuf = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    Ok(clean(&joined).to_string_lossy().into_owned())
}

/// `filepath.Clean` for absolute paths.
pub(crate) fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

pub(crate) fn create_dir_all_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(mode).create(p)
}

/// Go `makeAccountManager`: assembles the account manager and its supported backends. The
/// second value is the ephemeral keystore directory to remove when the node stops.
pub fn make_account_manager(conf: &Config) -> Result<(Manager, String), Error> {
    let (scrypt_n, scrypt_p, mut keydir) = conf.account_config()?;
    let mut ephemeral = String::new();
    if keydir.is_empty() {
        // There is no datadir.
        keydir = temp_dir("go-ethereum-keystore")?;
        ephemeral = keydir.clone();
    }
    create_dir_all_mode(Path::new(&keydir), 0o700)?;
    // Assemble the account manager and supported backends
    let mut backends: Vec<Arc<dyn Backend>> = vec![];
    if !conf.external_signer.is_empty() {
        log::info!("Using external signer url={}", conf.external_signer);
        match ExternalBackend::new(&conf.external_signer) {
            Ok(b) => backends.push(Arc::new(b)),
            Err(e) => return Err(Error::Other(format!("error connecting to external signer: {}", e))),
        }
    }
    if backends.is_empty() {
        // For now, we're using EITHER external signer OR local signers.
        backends.push(KeyStore::new(&keydir, scrypt_n, scrypt_p));
        if conf.usb {
            #[cfg(feature = "usb")]
            {
                use quorum_accounts::usbwallet::{hid::HidBackend, Hub};
                let b: Arc<dyn quorum_accounts::usbwallet::UsbBackend> = Arc::new(HidBackend::new());
                match Hub::new_ledger_hub(b.clone()) {
                    Ok(h) => backends.push(Arc::new(h)),
                    Err(e) => log::warn!("Failed to start Ledger hub, disabling: {}", e),
                }
                match Hub::new_trezor_hub_with_hid(b) {
                    Ok(h) => backends.push(Arc::new(h)),
                    Err(e) => log::warn!("Failed to start HID Trezor hub, disabling: {}", e),
                }
            }
            #[cfg(not(feature = "usb"))]
            log::warn!("Failed to start Ledger hub, disabling: USB support is not compiled in");
        }
        if !conf.smart_card_daemon_path.is_empty() {
            // The PC/SC transport (`pcsc` feature of quorum-accounts) is not linked by default.
            log::warn!("Failed to start smart card hub, disabling: PC/SC support is not compiled in");
        }
        if let Some(p) = &conf.plugins {
            if p.providers.contains_key(plugin::ACCOUNT_PLUGIN_INTERFACE_NAME) {
                backends.push(Arc::new(quorum_accounts::pluggable::Backend::new()));
            }
        }
    }
    Ok((Manager::new(quorum_accounts::manager::Config { insecure_unlock_allowed: conf.insecure_unlock_allowed }, backends), ephemeral))
}

/// `ioutil.TempDir("", pattern)`.
fn temp_dir(pattern: &str) -> Result<String, Error> {
    let mut r = [0u8; 4];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut r));
    let p = std::env::temp_dir().join(format!("{}{}", pattern, u32::from_le_bytes(r)));
    create_dir_all_mode(&p, 0o700)?;
    Ok(p.to_string_lossy().into_owned())
}

#[allow(dead_code)]
fn _defaults_used() -> (&'static str, i64, &'static str, i64, HttpTimeouts) {
    (DEFAULT_HTTP_HOST, DEFAULT_HTTP_PORT, DEFAULT_WS_HOST, DEFAULT_WS_PORT, DEFAULT_HTTP_TIMEOUTS)
}

/// Go `DefaultIPCEndpoint`: the IPC path used by default.
pub fn default_ipc_endpoint(client_identifier: &str) -> String {
    let id = if client_identifier.is_empty() {
        let p = progname();
        if p.is_empty() {
            panic!("empty executable name");
        }
        p
    } else {
        client_identifier.to_string()
    };
    let config = Config { data_dir: crate::defaults::default_data_dir(), ipc_path: format!("{}.ipc", id), ..Default::default() };
    config.ipc_endpoint()
}

/// Go `DefaultHTTPEndpoint`.
pub fn default_http_endpoint() -> String {
    Config { http_host: DEFAULT_HTTP_HOST.into(), http_port: DEFAULT_HTTP_PORT, ..Default::default() }.http_endpoint()
}

/// Go `DefaultWSEndpoint`.
pub fn default_ws_endpoint() -> String {
    Config { ws_host: DEFAULT_WS_HOST.into(), ws_port: DEFAULT_WS_PORT, ..Default::default() }.ws_endpoint()
}
