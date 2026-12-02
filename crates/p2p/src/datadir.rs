//! The data directory layout the p2p server relies on, as in `node/config.go` (`ResolvePath`,
//! `NodeDB`, `NodeKey`, `StaticNodes`, `TrustedNodes`, `parsePersistentNodes`). Files written by
//! a Go node are read as they are and files written here are readable by Go.

use crate::enode::{valid_schemes, Node};
use quorum_crypto::{generate_key, load_ecdsa, save_ecdsa, PrivateKey};
use std::path::{Path, PathBuf};

/// Go `datadirPrivateKey`.
pub const DATADIR_PRIVATE_KEY: &str = "nodekey";
/// Go `datadirDefaultKeyStore`.
pub const DATADIR_DEFAULT_KEY_STORE: &str = "keystore";
/// Go `datadirStaticNodes`.
pub const DATADIR_STATIC_NODES: &str = "static-nodes.json";
/// Go `datadirTrustedNodes`.
pub const DATADIR_TRUSTED_NODES: &str = "trusted-nodes.json";
/// Go `datadirNodeDatabase`.
pub const DATADIR_NODE_DATABASE: &str = "nodes";

/// The parts of Go's `node.Config` that locate p2p files.
#[derive(Clone, Debug, Default)]
pub struct DataDir {
    /// `Config.DataDir`; empty means ephemeral.
    pub data_dir: String,
    /// `Config.Name`; the instance directory below the data directory (`geth`).
    pub name: String,
}

/// Go `isOldGethResource`: resources whose location in geth 1.4 data directories is still
/// honoured; the value says whether to warn.
fn is_old_geth_resource(path: &str) -> Option<bool> {
    match path {
        "chaindata" | "nodes" => Some(true),
        "nodekey" | "static-nodes.json" | "trusted-nodes.json" => Some(false),
        _ => None,
    }
}

impl DataDir {
    pub fn new(data_dir: &str, name: &str) -> DataDir {
        DataDir { data_dir: data_dir.into(), name: name.into() }
    }

    /// Go `instanceDir`.
    pub fn instance_dir(&self) -> PathBuf {
        if self.data_dir.is_empty() {
            return PathBuf::new();
        }
        Path::new(&self.data_dir).join(&self.name)
    }

    /// Go `ResolvePath`: resolves path in the instance directory (empty if ephemeral).
    pub fn resolve_path(&self, path: &str) -> PathBuf {
        if Path::new(path).is_absolute() {
            return PathBuf::from(path);
        }
        if self.data_dir.is_empty() {
            return PathBuf::new();
        }
        // Backwards-compatibility: ensure that data directory files created by geth 1.4 are
        // used if they exist.
        if is_old_geth_resource(path).is_some() && self.name == "geth" {
            let old = Path::new(&self.data_dir).join(path);
            if quorum_common::path::file_exist(&old.to_string_lossy()) {
                return old;
            }
        }
        self.instance_dir().join(path)
    }

    /// Go `NodeDB`: the path of the node database (empty: ephemeral).
    pub fn node_db(&self) -> String {
        if self.data_dir.is_empty() {
            return String::new();
        }
        self.resolve_path(DATADIR_NODE_DATABASE).to_string_lossy().into_owned()
    }

    /// Go `NodeKey`: the persistent node key; generated and stored if it doesn't exist yet.
    pub fn node_key(&self) -> PrivateKey {
        // Generate ephemeral key if no datadir is being used.
        if self.data_dir.is_empty() {
            return generate_key();
        }
        let keyfile = self.resolve_path(DATADIR_PRIVATE_KEY);
        if let Ok(key) = load_ecdsa(&keyfile) {
            return key;
        }
        // No persistent key found, generate and store a new one.
        let key = generate_key();
        let instance_dir = Path::new(&self.data_dir).join(&self.name);
        if let Err(e) = create_dir_0700(&instance_dir) {
            crate::log::error_v(&format!("Failed to persist node key: {e}"), &[]);
            return key;
        }
        let keyfile = instance_dir.join(DATADIR_PRIVATE_KEY);
        if let Err(e) = save_ecdsa(&keyfile, &key) {
            crate::log::error_v(&format!("Failed to persist node key: {e}"), &[]);
        }
        key
    }

    /// Go `StaticNodes`.
    pub fn static_nodes(&self) -> Vec<Node> {
        self.parse_persistent_nodes(&self.resolve_path(DATADIR_STATIC_NODES))
    }

    /// Go `TrustedNodes`.
    pub fn trusted_nodes(&self) -> Vec<Node> {
        self.parse_persistent_nodes(&self.resolve_path(DATADIR_TRUSTED_NODES))
    }

    /// Go `parsePersistentNodes`: parses a list of discovery node URLs loaded from a JSON file.
    pub fn parse_persistent_nodes(&self, path: &Path) -> Vec<Node> {
        // Short circuit if no node config is present
        if self.data_dir.is_empty() {
            return vec![];
        }
        if std::fs::metadata(path).is_err() {
            return vec![];
        }
        crate::log::warn_v(&format!("Found deprecated node list file {}, please use the TOML config file instead.", path.display()), &[]);
        // Load the nodes from the config file.
        let nodelist: Vec<String> = match quorum_common::test_utils::load_json(&path.to_string_lossy()) {
            Ok(l) => l,
            Err(e) => {
                crate::log::error_v(&format!("Can't load node list file: {e}"), &[]);
                return vec![];
            }
        };
        // Interpret the list as a discovery node array
        let mut nodes = vec![];
        for url in nodelist {
            if url.is_empty() {
                continue;
            }
            match Node::parse(valid_schemes(), &url) {
                Ok(n) => nodes.push(n),
                Err(e) => crate::log::error_v(&format!("Node URL {url}: {e}\n"), &[]),
            }
        }
        nodes
    }
}

fn create_dir_0700(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}
