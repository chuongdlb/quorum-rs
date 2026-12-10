//! The file based node permissioning that `p2p/server.go` calls into
//! (`permission/core/permissions.go`: `IsNodePermissioned`, `ParsePermissionedNodes`,
//! `isNodeDisallowed`, `FileBasedPermissioning`). The files are the ones Go nodes use:
//! `<datadir>/permissioned-nodes.json` and `<datadir>/disallowed-nodes.json`, each a JSON array
//! of enode URL strings.

use crate::enode::{parse_v4, Node};
use std::path::Path;

/// Go `params.PERMISSIONED_CONFIG`.
pub const PERMISSIONED_CONFIG: &str = "permissioned-nodes.json";
/// Go `params.DISALLOWED_CONFIG`.
pub const DISALLOWED_CONFIG: &str = "disallowed-nodes.json";
/// Go `params.NODE_NAME_LENGTH`.
pub const NODE_NAME_LENGTH: usize = 32;

/// Go `core.FileBasedPermissioning`.
#[derive(Clone, Debug)]
pub struct FileBasedPermissioning {
    pub permission_file: String,
    pub disallowed_file: String,
}

impl Default for FileBasedPermissioning {
    /// Go `defaultFileBasedPermissioning`.
    fn default() -> Self {
        FileBasedPermissioning { permission_file: PERMISSIONED_CONFIG.into(), disallowed_file: DISALLOWED_CONFIG.into() }
    }
}

fn short(s: &str) -> &str {
    s.get(..NODE_NAME_LENGTH).unwrap_or(s)
}

impl FileBasedPermissioning {
    /// Go `NewFileBasedPermissoningWithPrefix`.
    pub fn with_prefix(prefix: &str) -> FileBasedPermissioning {
        FileBasedPermissioning {
            permission_file: format!("{prefix}-{PERMISSIONED_CONFIG}"),
            disallowed_file: format!("{prefix}-{DISALLOWED_CONFIG}"),
        }
    }

    /// Go `IsNodePermissionedEnode`.
    pub fn is_node_permissioned_enode(&self, _node: &Node, nodename: &str, current_node: &str, datadir: &str, direction: &str) -> bool {
        self.is_node_permissioned(nodename, current_node, datadir, direction)
    }

    /// Go `IsNodePermissioned`: checks if a given node is permissioned to connect to the chain.
    pub fn is_node_permissioned(&self, nodename: &str, current_node: &str, datadir: &str, direction: &str) -> bool {
        let permissioned: Vec<String> = self.parse_permissioned_nodes(datadir).iter().map(|n| n.id().to_string()).collect();
        crate::log::debug_v("IsNodePermissioned", &[("permissionedList", (format!("{permissioned:?}")).into())]);
        for v in &permissioned {
            if v == nodename {
                crate::log::debug_v(
                    "IsNodePermissioned",
                    &[("connection", direction.into()), ("nodename", short(nodename).into()), ("ALLOWED-BY", short(current_node).into())],
                );
                // check if the node is disallowed
                return !self.is_node_disallowed(nodename, datadir);
            }
        }
        crate::log::debug_v(
            "IsNodePermissioned",
            &[("connection", direction.into()), ("nodename", short(nodename).into()), ("DENIED-BY", short(current_node).into())],
        );
        false
    }

    /// Go `ParsePermissionedNodes`.
    pub fn parse_permissioned_nodes(&self, data_dir: &str) -> Vec<Node> {
        crate::log::debug_v("parsePermissionedNodes", &[("DataDir", data_dir.into()), ("file", self.permission_file.clone().into())]);
        let path = Path::new(data_dir).join(&self.permission_file);
        if let Err(e) = std::fs::metadata(&path) {
            crate::log::error_v(
                "Read Error for permissioned-nodes file. This is because 'permissioned' flag is specified but no permissioned-nodes file is present.",
                &[("fileName", self.permission_file.clone().into()), ("err", e.to_string().into())],
            );
            return vec![];
        }
        // Load the nodes from the config file
        let blob = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                crate::log::error_v("parsePermissionedNodes: Failed to access nodes", &[("err", e.to_string().into())]);
                return vec![];
            }
        };
        let nodelist: Vec<String> = match serde_json::from_slice(&blob) {
            Ok(l) => l,
            Err(e) => {
                crate::log::error_v("parsePermissionedNodes: Failed to load nodes", &[("err", e.to_string().into())]);
                return vec![];
            }
        };
        // Interpret the list as a discovery node array
        let mut nodes = vec![];
        for url in nodelist {
            if url.is_empty() {
                crate::log::error_v("parsePermissionedNodes: Node URL blank", &[]);
                continue;
            }
            match parse_v4(&url) {
                Ok(n) => nodes.push(n),
                Err(e) => crate::log::error_v("parsePermissionedNodes: Node URL", &[("url", url.clone().into()), ("err", e.to_string().into())]),
            }
        }
        nodes
    }

    /// Go `isNodeDisallowed`: checks if the node is disallowed.
    ///
    /// Deviation: Go ignores the `ParseV4` error and dereferences the nil node, so an invalid
    /// entry in the file panics (and takes the node down). Here the file is treated like an
    /// unparsable one and the node is denied (fail closed), as Go does for invalid JSON.
    pub fn is_node_disallowed(&self, node_name: &str, data_dir: &str) -> bool {
        crate::log::debug_v("isNodeDisallowed", &[("DataDir", data_dir.into()), ("file", self.disallowed_file.clone().into())]);
        let path = Path::new(data_dir).join(&self.disallowed_file);
        if let Err(e) = std::fs::metadata(&path) {
            crate::log::debug_v(
                "Read Error for disallowed-nodes file. disallowed-nodes file is not present.",
                &[("fileName", self.disallowed_file.clone().into()), ("err", e.to_string().into())],
            );
            return false;
        }
        let blob = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                crate::log::debug_v("isNodeDisallowed: Failed to access nodes", &[("err", e.to_string().into())]);
                return true;
            }
        };
        let nodelist: Vec<String> = match serde_json::from_slice(&blob) {
            Ok(l) => l,
            Err(e) => {
                crate::log::debug_v("parsePermissionedNodes: Failed to load nodes", &[("err", e.to_string().into())]);
                return true;
            }
        };
        for v in nodelist {
            match parse_v4(&v) {
                Ok(n) => {
                    if node_name == n.id().to_string() {
                        return true;
                    }
                }
                Err(e) => {
                    crate::log::error_v("isNodeDisallowed: invalid node URL (Go panics here)", &[("url", v.into()), ("err", e.to_string().into())]);
                    return true;
                }
            }
        }
        false
    }
}

/// Go `core.IsNodePermissioned` (the package level function using the default file names).
pub fn is_node_permissioned(nodename: &str, current_node: &str, datadir: &str, direction: &str) -> bool {
    FileBasedPermissioning::default().is_node_permissioned(nodename, current_node, datadir, direction)
}
