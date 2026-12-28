//! `permission/core/types/backend.go`: `permission-config.json` (`PermissionConfig`,
//! `ParsePermissionConfig`), the permissioned-nodes.json / disallowed-nodes.json writers
//! (`UpdateFile`, `UpdateDisallowedNodes`, `UpdatePermissionedNodes`, `DisconnectNode`) and the
//! error values of the package.
//!
//! # `permission-config.json` is decoded like Go does
//!
//! `ParsePermissionConfig` ignores the error of `json.Unmarshal` (it only logs it), so the result
//! depends on how far the decoder got:
//!
//! * a document that is not valid JSON leaves the zero configuration;
//! * a member of the wrong JSON type (for example a number for `nwAdminOrg`) is skipped and the
//!   decoding goes on;
//! * a malformed address (`common.Address.UnmarshalJSON` fails) or a `subOrgDepth` / `subOrgBreadth`
//!   that is not an integer number stops the decoding there: the members after it keep their zero
//!   value, the members before it are kept;
//! * member names match case insensitively, a duplicate member overwrites the earlier one, unknown
//!   members are ignored.
//!
//! The checks that follow are Go's: model present and `v1` or `v2` (case insensitive), at least one
//! account, depth and breadth not 0, the interface address not zero. Go dereferences a nil
//! `*big.Int` when `subOrgDepth` (or, once the depth is not 0, `subOrgBreadth`) is missing or
//! `null`: it panics and the node does not start. Here that is an error as well.

use std::net::ToSocketAddrs;
use std::path::Path;
use std::sync::Mutex;

use num_bigint::BigInt;
use quorum_common::Address;
use quorum_p2p::enode::{parse_v4, Node};

use crate::gojson::{fold_eq, marshal_string, marshal_strings, parse, J};

pub const PERMISSION_V1: &str = "v1";
pub const PERMISSION_V2: &str = "v2";

pub const PERMISSION_MODEL_CONFIG: &str = quorum_params::PERMISSION_MODEL_CONFIG;
pub const PERMISSIONED_CONFIG: &str = quorum_params::PERMISSIONED_CONFIG;
pub const DISALLOWED_CONFIG: &str = quorum_params::DISALLOWED_CONFIG;

// ----- the error values of `permission/core/types` (compared by text, as Go callers do) -----

pub const ERR_INVALID_INPUT: &str = "Invalid input";
pub const ERR_INVALID_ROLE: &str = "Invalid role";
pub const ERR_NOT_NETWORK_ADMIN: &str = "Operation can be performed by network admin only. Account not a network admin.";
pub const ERR_NOT_ORG_ADMIN: &str = "Operation can be performed by org admin only. Account not a org admin.";
pub const ERR_NODE_PRESENT: &str = "EnodeId already part of network.";
pub const ERR_INVALID_NODE: &str = "Invalid enode id";
pub const ERR_INVALID_ACCOUNT: &str = "Invalid account id";
pub const ERR_ORG_EXISTS: &str = "Org already exist";
pub const ERR_PENDING_APPROVALS: &str = "Pending approvals for the organization. Approve first";
pub const ERR_NOTHING_TO_APPROVE: &str = "Nothing to approve";
pub const ERR_OP_NOT_ALLOWED: &str = "Operation not allowed";
pub const ERR_NODE_ORG_MISMATCH: &str = "Enode id passed does not belong to the organization.";
pub const ERR_BLACKLISTED_NODE: &str = "Blacklisted node. Operation not allowed";
pub const ERR_BLACKLISTED_ACCOUNT: &str = "Blacklisted account. Operation not allowed";
pub const ERR_ACCOUNT_ORG_ADMIN: &str = "Account already org admin for the org";
pub const ERR_ORG_ADMIN_EXISTS: &str = "Org admin exist for the org";
pub const ERR_ACCOUNT_IN_USE: &str = "Account already in use in another organization";
pub const ERR_ROLE_EXISTS: &str = "Role exist for the org";
pub const ERR_ROLE_ACTIVE: &str = "Accounts linked to the role. Cannot be removed";
pub const ERR_ADMIN_ROLES: &str = "Admin role cannot be removed";
pub const ERR_INVALID_ORG_NAME: &str = "Org id cannot contain special characters";
pub const ERR_INVALID_PARENT_ORG: &str = "Invalid parent org id";
pub const ERR_ACCOUNT_NOT_THERE: &str = "Account does not exist";
pub const ERR_ORG_NOT_OWNER: &str = "Account does not belong to this org";
pub const ERR_MAX_DEPTH: &str = "Max depth for sub orgs reached";
pub const ERR_MAX_BREADTH: &str = "Max breadth for sub orgs reached";
pub const ERR_NODE_DOES_NOT_EXISTS: &str = "Node does not exist";
pub const ERR_ORG_DOES_NOT_EXISTS: &str = "Org does not exist";
pub const ERR_INACTIVE_ROLE: &str = "Role is already inactive";
pub const ERR_NOT_MASTER_ORG: &str = "Org is not a master org";
pub const ERR_HOST_NAME_NOT_SUPPORTED: &str = "Hostname not supported in the network";
pub const ERR_NO_PERMISSION_FOR_TXN: &str = "account does not have permission for the transaction";

/// `PermissionConfig`: the bootstrap configuration (`permission-config.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionConfig {
    pub permissions_model: String,
    pub upgrdable_address: Address,
    pub interface_address: Address,
    pub impl_address: Address,
    pub node_mgr_address: Address,
    pub account_mgr_address: Address,
    pub role_mgr_address: Address,
    pub voter_mgr_address: Address,
    pub org_mgr_address: Address,
    pub nw_admin_org: String,
    pub nw_admin_role: String,
    pub org_admin_role: String,
    /// initial list of accounts that need full access (`None`: Go's nil slice)
    pub accounts: Option<Vec<Address>>,
    pub sub_org_depth: Option<BigInt>,
    pub sub_org_breadth: Option<BigInt>,
}

impl PermissionConfig {
    /// `IsEmpty`
    pub fn is_empty(&self) -> bool {
        self.interface_address == Address::default()
    }

    /// `json.Marshal(PermissionConfig)`: what the Go tests write; useful to produce a file.
    pub fn to_json(&self) -> String {
        let a = |x: &Address| format!("\"{}\"", x.to_hex());
        let b = |x: &Option<BigInt>| x.as_ref().map(|v| v.to_string()).unwrap_or_else(|| "null".into());
        let accounts = match &self.accounts {
            None => "null".to_string(),
            Some(l) => format!("[{}]", l.iter().map(a).collect::<Vec<_>>().join(",")),
        };
        format!(
            "{{\"permissionModel\":{},\"upgrdableAddress\":{},\"interfaceAddress\":{},\"implAddress\":{},\"nodeMgrAddress\":{},\"accountMgrAddress\":{},\"roleMgrAddress\":{},\"voterMgrAddress\":{},\"orgMgrAddress\":{},\"nwAdminOrg\":{},\"nwAdminRole\":{},\"orgAdminRole\":{},\"accounts\":{},\"subOrgDepth\":{},\"subOrgBreadth\":{}}}",
            marshal_string(&self.permissions_model),
            a(&self.upgrdable_address),
            a(&self.interface_address),
            a(&self.impl_address),
            a(&self.node_mgr_address),
            a(&self.account_mgr_address),
            a(&self.role_mgr_address),
            a(&self.voter_mgr_address),
            a(&self.org_mgr_address),
            marshal_string(&self.nw_admin_org),
            marshal_string(&self.nw_admin_role),
            marshal_string(&self.org_admin_role),
            accounts,
            b(&self.sub_org_depth),
            b(&self.sub_org_breadth),
        )
    }
}

/// `common.Address.UnmarshalJSON` of a JSON value; `Err` is a decoding error that stops the
/// decoder. The text between the quotes is used raw (no unescaping), as `hexutil` does.
fn address_of(v: &J) -> Result<Address, String> {
    match v {
        J::Str(_, raw) => {
            let t = raw.as_str();
            let t = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                Some(t) => t,
                None => return Err("hex string without 0x prefix".into()),
            };
            if t.len() % 2 != 0 {
                return Err("hex string of odd length".into());
            }
            if t.len() / 2 != 20 {
                return Err(format!("hex string has length {}, want 40 for common.Address", t.len()));
            }
            let mut out = [0u8; 20];
            for (i, o) in out.iter_mut().enumerate() {
                *o = u8::from_str_radix(&t[2 * i..2 * i + 2], 16).map_err(|_| "invalid hex string".to_string())?;
            }
            Ok(Address(out))
        }
        _ => Err("json: cannot unmarshal non-string into Go value of type common.Address".into()),
    }
}

/// `(*big.Int).UnmarshalJSON`: `null` is a no-op, an integer number token is parsed, anything else
/// is an error that stops the decoder.
fn big_of(v: &J) -> Result<Option<BigInt>, String> {
    match v {
        J::Null => Ok(None),
        J::Num(t) if !t.contains(['.', 'e', 'E']) => t.parse::<BigInt>().map(Some).map_err(|e| e.to_string()),
        _ => Err("math/big: cannot unmarshal into a *big.Int".into()),
    }
}

/// What Go leaves in a `*big.Int` field after `UnmarshalJSON` failed (observed with the Go oracle,
/// `diff_permission_config_corpus`): `UnmarshalText` scans the integer prefix into the value before it
/// notices the trailing text, so `4.5` leaves 4 and `1e1` leaves 1 (and the error stops the decoder);
/// a string, boolean, object or array leaves a zero value.
fn big_after_error(v: &J) -> Option<BigInt> {
    match v {
        J::Num(t) => {
            let end = t.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(t.len());
            Some(t[..end].parse::<BigInt>().unwrap_or_else(|_| BigInt::from(0)))
        }
        J::Null => None,
        _ => Some(BigInt::from(0)),
    }
}

/// `json.Unmarshal(blob, &permConfig)` with the partial result Go leaves behind on an error
/// (see the module documentation). The second value is the error Go would have logged.
pub fn decode_permission_config(blob: &[u8]) -> (PermissionConfig, Option<String>) {
    let mut c = PermissionConfig::default();
    let doc = match parse(blob) {
        Ok(d) => d,
        Err(e) => return (c, Some(e)),
    };
    let members = match doc {
        J::Obj(m) => m,
        J::Null => return (c, None),
        _ => return (c, Some("json: cannot unmarshal into Go value of type types.PermissionConfig".into())),
    };
    let mut type_err: Option<String> = None;
    for (key, val) in &members {
        let field = FIELDS.iter().find(|f| *f == key).or_else(|| FIELDS.iter().find(|f| fold_eq(f, key)));
        let field = match field {
            Some(f) => *f,
            None => continue,
        };
        macro_rules! string_field {
            ($dst:expr) => {
                match val {
                    J::Str(s, _) => $dst = s.clone(),
                    J::Null => {}
                    _ => type_err = Some(format!("json: cannot unmarshal into Go struct field of type string ({field})")),
                }
            };
        }
        macro_rules! address_field {
            ($dst:expr) => {
                match address_of(val) {
                    Ok(a) => $dst = a,
                    Err(e) => return (c, Some(e)),
                }
            };
        }
        match field {
            "permissionModel" => string_field!(c.permissions_model),
            "upgrdableAddress" => address_field!(c.upgrdable_address),
            "interfaceAddress" => address_field!(c.interface_address),
            "implAddress" => address_field!(c.impl_address),
            "nodeMgrAddress" => address_field!(c.node_mgr_address),
            "accountMgrAddress" => address_field!(c.account_mgr_address),
            "roleMgrAddress" => address_field!(c.role_mgr_address),
            "voterMgrAddress" => address_field!(c.voter_mgr_address),
            "orgMgrAddress" => address_field!(c.org_mgr_address),
            "nwAdminOrg" => string_field!(c.nw_admin_org),
            "nwAdminRole" => string_field!(c.nw_admin_role),
            "orgAdminRole" => string_field!(c.org_admin_role),
            "accounts" => match val {
                J::Null => c.accounts = None,
                J::Arr(items) => {
                    // decoding into the existing slice: the elements are overwritten from index 0,
                    // an element that fails stays in the slice as the zero address
                    let mut list: Vec<Address> = Vec::new();
                    for item in items {
                        match address_of(item) {
                            Ok(a) => list.push(a),
                            Err(e) => {
                                list.push(Address::default());
                                c.accounts = Some(list);
                                return (c, Some(e));
                            }
                        }
                    }
                    c.accounts = Some(list);
                }
                _ => type_err = Some("json: cannot unmarshal into Go struct field of type []common.Address".into()),
            },
            "subOrgDepth" => match big_of(val) {
                Ok(v) => c.sub_org_depth = v,
                Err(e) => {
                    c.sub_org_depth = big_after_error(val);
                    return (c, Some(e));
                }
            },
            "subOrgBreadth" => match big_of(val) {
                Ok(v) => c.sub_org_breadth = v,
                Err(e) => {
                    c.sub_org_breadth = big_after_error(val);
                    return (c, Some(e));
                }
            },
            _ => {}
        }
    }
    (c, type_err)
}

const FIELDS: [&str; 15] = [
    "permissionModel",
    "upgrdableAddress",
    "interfaceAddress",
    "implAddress",
    "nodeMgrAddress",
    "accountMgrAddress",
    "roleMgrAddress",
    "voterMgrAddress",
    "orgMgrAddress",
    "nwAdminOrg",
    "nwAdminRole",
    "orgAdminRole",
    "accounts",
    "subOrgDepth",
    "subOrgBreadth",
];

/// The checks of `ParsePermissionConfig` after the (error ignoring) decoding.
pub fn validate_permission_config(mut c: PermissionConfig) -> Result<PermissionConfig, String> {
    let name = PERMISSION_MODEL_CONFIG;
    if c.permissions_model.is_empty() {
        return Err(format!("permissions model type not passed in {name}. Network cannot boot up"));
    }
    c.permissions_model = c.permissions_model.to_lowercase();
    if c.permissions_model != PERMISSION_V2 && c.permissions_model != PERMISSION_V1 {
        return Err(format!("invalid permissions model type passed in {name}. Network cannot boot up"));
    }
    if c.accounts.as_ref().map_or(true, |a| a.is_empty()) {
        return Err(format!("no accounts given in {name}. Network cannot boot up"));
    }
    let zero = BigInt::from(0);
    match (&c.sub_org_depth, &c.sub_org_breadth) {
        (None, _) => return Err("sub org depth is missing (the Go node panics here)".to_string()),
        (Some(d), _) if *d == zero => return Err(format!("sub org breadth depth not passed in {name}. Network cannot boot up")),
        (Some(_), None) => return Err("sub org breadth is missing (the Go node panics here)".to_string()),
        (_, Some(b)) if *b == zero => return Err(format!("sub org breadth depth not passed in {name}. Network cannot boot up")),
        _ => {}
    }
    if c.is_empty() {
        return Err(format!("missing contract addresses in {name}"));
    }
    Ok(c)
}

/// `ParsePermissionConfig` of the bytes of the file.
pub fn parse_permission_config_bytes(blob: &[u8]) -> Result<PermissionConfig, String> {
    // Go's decoder nests up to 10000 levels (goroutine stacks grow); the recursive parser needs a
    // stack for that, wherever the caller runs.
    let blob = blob.to_vec();
    std::thread::Builder::new()
        .name("permission-config".into())
        .stack_size(512 << 20)
        .spawn(move || parse_permission_config_inner(&blob))
        .map_err(|e| format!("cannot parse the permission configuration: {e}"))?
        .join()
        .unwrap_or_else(|_| Err("cannot parse the permission configuration: parser crashed".into()))
}

fn parse_permission_config_inner(blob: &[u8]) -> Result<PermissionConfig, String> {
    let (c, err) = decode_permission_config(blob);
    if let Some(e) = err {
        quorum_p2p::log::error_v("error unmarshalling the file", &[("err", e.into()), ("file", PERMISSION_MODEL_CONFIG.into())]);
    }
    validate_permission_config(c)
}

/// `ParsePermissionConfig(dir)`: reads `<dir>/permission-config.json`.
pub fn parse_permission_config(dir: &Path) -> Result<PermissionConfig, String> {
    let full = dir.join(PERMISSION_MODEL_CONFIG);
    let blob = std::fs::read(&full).map_err(|e| {
        quorum_p2p::log::error_v("can't open file", &[("file", full.display().to_string().into()), ("error", e.to_string().into())]);
        // Go: `open <path>: no such file or directory`
        format!("open {}: {}", full.display(), go_io_error(&e))
    })?;
    parse_permission_config_bytes(&blob)
}

fn go_io_error(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file or directory".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => e.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// permissioned-nodes.json and disallowed-nodes.json

/// `NodeOperation`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeOperation {
    Add,
    Delete,
}

/// `mux`: the writers of the files are serialised.
static FILE_MUX: Mutex<()> = Mutex::new(());

/// `UpdateFile`: adds or deletes an entry in a JSON list of enode URLs. The file is written
/// with the bytes `json.Marshal` produces (`&` as `&`), as Go does.
///
/// Go panics (slice bounds) when an entry is deleted from a file that is being created; that is an
/// error here.
pub fn update_file(file_name: &Path, enode_id: &str, operation: NodeOperation, create_file: bool) -> Result<(), String> {
    // Load the nodes from the config file
    let mut node_list: Option<Vec<String>> = None;
    let mut index = 0usize;
    // if createFile is false means the file is already existing. read the file
    if !create_file {
        let blob = std::fs::read(file_name).map_err(|e| format!("open {}: {}", file_name.display(), go_io_error(&e)))?;
        node_list = unmarshal_string_list(&blob)?;
        // logic to update the permissioned-nodes.json file based on action
        let mut rec_exists = false;
        for (i, eid) in node_list.as_deref().unwrap_or(&[]).iter().enumerate() {
            if eid == enode_id {
                index = i;
                rec_exists = true;
                break;
            }
        }
        if (operation == NodeOperation::Add && rec_exists) || (operation == NodeOperation::Delete && !rec_exists) {
            return Ok(());
        }
    }
    match operation {
        NodeOperation::Add => node_list.get_or_insert_with(Vec::new).push(enode_id.to_string()),
        NodeOperation::Delete => match node_list.as_mut() {
            Some(l) if index < l.len() => {
                l.remove(index);
            }
            _ => return Err("runtime error: slice bounds out of range".to_string()),
        },
    }
    let blob = marshal_strings(&node_list);
    let _g = FILE_MUX.lock().unwrap_or_else(|e| e.into_inner());
    write_file(file_name, blob.as_bytes()).map_err(|e| format!("open {}: {}", file_name.display(), go_io_error(&e)))
}

fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o644).open(path)?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)
    }
}

/// `json.Unmarshal(blob, &[]string)`: `null` is nil; an element that is not a string (or `null`,
/// which leaves ""), or anything but an array, fails.
fn unmarshal_string_list(blob: &[u8]) -> Result<Option<Vec<String>>, String> {
    match parse(blob)? {
        J::Null => Ok(None),
        J::Arr(items) => {
            let mut out = vec![];
            for it in items {
                match it {
                    J::Str(s, _) => out.push(s),
                    J::Null => out.push(String::new()),
                    _ => return Err("json: cannot unmarshal into Go value of type string".into()),
                }
            }
            Ok(Some(out))
        }
        _ => Err("json: cannot unmarshal into Go value of type []string".into()),
    }
}

/// `UpdateDisallowedNodes`: populates the disallowed Node information into the
/// disallowed-nodes.json file, creating the file if it does not exist.
pub fn update_disallowed_nodes(data_dir: &Path, url: &str, operation: NodeOperation) -> Result<(), String> {
    let path = data_dir.join(DISALLOWED_CONFIG);
    let mut file_exists = true;
    // Check if the file is existing. If the file is not existing create the file
    if std::fs::metadata(&path).is_err() {
        std::fs::OpenOptions::new().read(true).write(true).create(true).open(&path).map_err(|e| format!("open {}: {}", path.display(), go_io_error(&e)))?;
        file_exists = false;
    }
    update_file(&path, url, operation, !file_exists)
}

/// What the node offers to cut a connection (`node.Server().RemovePeer` and the raft API).
pub trait PeerControl: Send + Sync {
    /// `node.Server() != nil`
    fn has_p2p_server(&self) -> bool;
    /// `node.Server().RemovePeer(node)`
    fn remove_peer(&self, node: &Node);
    /// `raft.NewPublicRaftAPI(raftService)`: `GetRaftId(enodeUrl)` and `RemovePeer(raftId)`.
    /// `None` when the raft service is not running (Go's `node.Lifecycle(&raftService)` fails and
    /// nothing is done); `Some(Err)` when the raft id of the node is not known.
    fn remove_raft_peer(&self, enode_url: &str) -> Option<Result<(), String>>;
}

/// `DisconnectNode`: disconnect the node from the network.
pub fn disconnect_node(peers: &dyn PeerControl, enode_id: &str, is_raft: bool) -> Result<(), String> {
    if is_raft {
        if let Some(r) = peers.remove_raft_peer(enode_id) {
            r?;
        }
    } else {
        // Istanbul or clique - disconnect the peer
        if peers.has_p2p_server() {
            let n = parse_v4(enode_id).map_err(|e| e.to_string())?;
            peers.remove_peer(&n);
        }
    }
    Ok(())
}

/// `UpdatePermissionedNodes`: updates the node information in the permissioned-nodes.json file
/// from the node management activities in the smart contract.
pub fn update_permissioned_nodes(peers: &dyn PeerControl, data_dir: &Path, enode_id: &str, operation: NodeOperation, is_raft: bool) -> Result<(), String> {
    let path = data_dir.join(PERMISSIONED_CONFIG);
    if let Err(e) = std::fs::metadata(&path) {
        return Err(format!("stat {}: {}", path.display(), go_io_error(&e)));
    }
    update_file(&path, enode_id, operation, false)?;
    if operation == NodeOperation::Delete {
        disconnect_node(peers, enode_id, is_raft)?;
    }
    Ok(())
}

/// The IP address of a node as a string, resolving a DNS hostname when the record carries
/// no stored IP. `Node::ip()` itself never does blocking DNS (KNOWN-ISSUES.md #2); the
/// permission service needs the concrete address to write into the node contract, as Go's
/// parse-time lookup provided it. An unresolvable name is `<nil>` like Go's `net.IP.String`.
pub(crate) fn node_ip_string(n: &Node) -> String {
    if let Some(ip) = n.ip() {
        return ip_string(&ip);
    }
    let host = n.host();
    if !host.is_empty() {
        if let Ok(addrs) = (host.as_str(), 0u16).to_socket_addrs() {
            if let Some(a) = addrs.into_iter().next() {
                return ip_string(&a.ip());
            }
        }
    }
    "<nil>".to_string()
}

/// `GetNodeDetails`: (enode id, ip, tcp port, raft port) of an enode URL.
pub fn get_node_details(url: &str, is_raft: bool, use_dns: bool) -> Result<(String, String, u16, u16), String> {
    // validate Node id and
    if url.is_empty() {
        return Err("invalid Node id. empty url".to_string());
    }
    let n = parse_v4(url).map_err(|e| format!("invalid Node id. {e}"))?;
    let mut ip = node_ip_string(&n);
    if is_raft && use_dns && !n.host().is_empty() {
        ip = n.host();
    }
    Ok((n.enode_id(), ip, n.tcp(), n.raft_port()))
}

/// Go `net.IP.String()` (`<nil>` for no IP).
fn ip_string(ip: &std::net::IpAddr) -> String {
    match ip {
        std::net::IpAddr::V4(v4) => v4.to_string(),
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => v6.to_string(),
        },
    }
}
