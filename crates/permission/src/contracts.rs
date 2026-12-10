//! The permission contracts (`permission/v1/bind`, `permission/v2/bind`).
//!
//! Go has generated bindings (`abigen`, about 13 000 lines). Here the ABI JSON and the deployment
//! bytecode of the eight contracts of each model are data (`data/v1`, `data/v2`, written out from
//! the generated `*ABI` and `*Bin` constants) and the calls the permission service makes are
//! hand written on `quorum_accounts::abi::bind::BoundContract`, which is what the generated code
//! calls.
//!
//! [`Contracts`] is the Go `Init` of `permission/v1/contract.go` and `permission/v2/contract.go`
//! (binding of the contracts, the read methods with `Pending: true`, and the transactions of the
//! node itself) plus the per request `PermInterfaceSession` the service objects of the API use.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use num_bigint::BigInt;
use quorum_accounts::abi::bind::{deploy_contract, new_keyed_transactor_with_chain_id, BindError, BoundContract, CallOpts, ContractBackend, TransactOpts};
use quorum_accounts::abi::{Abi, Value};
use quorum_common::{Address, U256};
use quorum_crypto::PrivateKey;
use quorum_types::{Log, Transaction};

use crate::config::PermissionConfig;
use crate::core::get_node_url;

/// `permission model`: `v1` (the original) or `v2` (aligned with the EEA specs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V1,
    V2,
}

/// The eight contracts of a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    PermUpgr,
    PermInterface,
    PermImpl,
    NodeManager,
    RoleManager,
    AcctManager,
    OrgManager,
    VoterManager,
}

pub const ALL_KINDS: [Kind; 8] =
    [Kind::PermUpgr, Kind::PermInterface, Kind::PermImpl, Kind::NodeManager, Kind::RoleManager, Kind::AcctManager, Kind::OrgManager, Kind::VoterManager];

macro_rules! data {
    ($v:literal, $n:literal) => {
        (include_str!(concat!("../data/", $v, "/", $n, ".abi")), include_str!(concat!("../data/", $v, "/", $n, ".bin")))
    };
}

/// `<Name>ABI` and `<Name>Bin` (without the `0x`).
pub fn contract_data(version: Version, kind: Kind) -> (&'static str, &'static str) {
    match (version, kind) {
        (Version::V1, Kind::PermUpgr) => data!("v1", "PermUpgr"),
        (Version::V1, Kind::PermInterface) => data!("v1", "PermInterface"),
        (Version::V1, Kind::PermImpl) => data!("v1", "PermImpl"),
        (Version::V1, Kind::NodeManager) => data!("v1", "NodeManager"),
        (Version::V1, Kind::RoleManager) => data!("v1", "RoleManager"),
        (Version::V1, Kind::AcctManager) => data!("v1", "AcctManager"),
        (Version::V1, Kind::OrgManager) => data!("v1", "OrgManager"),
        (Version::V1, Kind::VoterManager) => data!("v1", "VoterManager"),
        (Version::V2, Kind::PermUpgr) => data!("v2", "PermUpgr"),
        (Version::V2, Kind::PermInterface) => data!("v2", "PermInterface"),
        (Version::V2, Kind::PermImpl) => data!("v2", "PermImpl"),
        (Version::V2, Kind::NodeManager) => data!("v2", "NodeManager"),
        (Version::V2, Kind::RoleManager) => data!("v2", "RoleManager"),
        (Version::V2, Kind::AcctManager) => data!("v2", "AcctManager"),
        (Version::V2, Kind::OrgManager) => data!("v2", "OrgManager"),
        (Version::V2, Kind::VoterManager) => data!("v2", "VoterManager"),
    }
}

/// The parsed ABI of a contract (cached).
pub fn parsed_abi(version: Version, kind: Kind) -> &'static Abi {
    static ABIS: OnceLock<BTreeMap<(u8, u8), Abi>> = OnceLock::new();
    let m = ABIS.get_or_init(|| {
        let mut m = BTreeMap::new();
        for v in [Version::V1, Version::V2] {
            for k in ALL_KINDS {
                m.insert((v as u8, k as u8), Abi::from_json(contract_data(v, k).0.as_bytes()).expect("the permission contract ABI is valid"));
            }
        }
        m
    });
    &m[&(version as u8, kind as u8)]
}

/// `common.FromHex(<Name>Bin)`.
pub fn bytecode(version: Version, kind: Kind) -> Vec<u8> {
    quorum_common::bytes::from_hex(contract_data(version, kind).1.trim())
}

fn err<T: std::fmt::Display>(e: T) -> String {
    e.to_string()
}

// ----- output decoding -----

fn out_string(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        o => Err(format!("unexpected string output {o:?}")),
    }
}
fn out_big(v: &Value) -> Result<BigInt, String> {
    match v {
        Value::Uint(n) | Value::Int(n) => Ok(n.clone()),
        o => Err(format!("unexpected integer output {o:?}")),
    }
}
fn out_bool(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        o => Err(format!("unexpected bool output {o:?}")),
    }
}
fn out_addr(v: &Value) -> Result<Address, String> {
    match v {
        Value::Address(a) => Ok(*a),
        o => Err(format!("unexpected address output {o:?}")),
    }
}

/// `uint256` as Go's `big.Int.Int64()` (low 64 bits, sign kept).
pub fn int64_of(n: &BigInt) -> i64 {
    let (sign, digits) = n.to_u64_digits();
    let low = digits.first().copied().unwrap_or(0) as i64;
    if sign == num_bigint::Sign::Minus {
        low.wrapping_neg()
    } else {
        low
    }
}

/// `big.Int.Uint64()`
pub fn uint64_of(n: &BigInt) -> u64 {
    int64_of(n) as u64
}

fn uv(n: u64) -> Value {
    Value::uint(n)
}

/// A role as `getRoleDetails` and `getRoleDetailsFromIndex` return it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleDetails {
    pub role_id: String,
    pub org_id: String,
    pub access_type: BigInt,
    pub voter: bool,
    pub admin: bool,
    pub active: bool,
}

/// The tuple `getAccountDetails` and `getAccountDetailsFromIndex` return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountDetails {
    pub account: Address,
    pub org_id: String,
    pub role_id: String,
    pub status: BigInt,
    pub org_admin: bool,
}

/// What `getOrgInfo` and `getOrgDetails` return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgDetails {
    pub org_id: String,
    pub parent_org_id: String,
    pub ultimate_parent: String,
    pub level: BigInt,
    pub status: BigInt,
}

/// A node as `Init.GetNodeDetails*` returns it: the URL is built from the contract's fields in the
/// V2 model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeDetails {
    pub org_id: String,
    pub url: String,
    pub status: BigInt,
}

/// `getPendingOp`: (org, url, account, operation)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOp {
    pub org_id: String,
    pub url: String,
    pub account: Address,
    pub op: BigInt,
}

/// The fixed transaction settings of the node's own transactions (`initSession`).
pub const INIT_GAS_LIMIT: u64 = 47_000_000;

/// The bound contracts of one permission model and the calls the service needs.
pub struct Contracts {
    pub version: Version,
    pub config: PermissionConfig,
    pub is_raft: bool,
    pub use_dns: bool,
    pub upgr: BoundContract,
    pub interf: BoundContract,
    pub acct: BoundContract,
    pub node: BoundContract,
    pub role: BoundContract,
    pub org: BoundContract,
    backend: Arc<dyn ContractBackend>,
    /// `PermInterfSession.TransactOpts` of `Init`: the node key signs, no gas price.
    init_opts: TransactOpts,
}

fn bind(version: Version, kind: Kind, addr: Address, backend: &Arc<dyn ContractBackend>) -> BoundContract {
    BoundContract::new(addr, parsed_abi(version, kind).clone(), Some(backend.clone()), Some(backend.clone()), Some(backend.clone()))
}

fn pending() -> CallOpts {
    CallOpts { pending: true, ..Default::default() }
}

impl Contracts {
    /// `NewPermissionContractService` + `BindContracts` + `initSession`: binds the contracts at the
    /// addresses of the configuration. `key` is the node key, `chain_id` the chain id of the
    /// transactions it signs.
    pub fn new(
        version: Version,
        config: &PermissionConfig,
        backend: Arc<dyn ContractBackend>,
        key: PrivateKey,
        chain_id: Option<U256>,
        is_raft: bool,
        use_dns: bool,
    ) -> Result<Contracts, String> {
        let mut auth = new_keyed_transactor_with_chain_id(key, chain_id.as_ref()).map_err(|e| format!("V2 Permissioning failed to initialise: {e}"))?;
        auth.gas_limit = INIT_GAS_LIMIT;
        auth.gas_price = Some(U256::ZERO);
        auth.nonce = None;
        auth.value = None;
        Ok(Contracts {
            version,
            config: config.clone(),
            is_raft,
            use_dns,
            upgr: bind(version, Kind::PermUpgr, config.upgrdable_address, &backend),
            interf: bind(version, Kind::PermInterface, config.interface_address, &backend),
            acct: bind(version, Kind::AcctManager, config.account_mgr_address, &backend),
            node: bind(version, Kind::NodeManager, config.node_mgr_address, &backend),
            role: bind(version, Kind::RoleManager, config.role_mgr_address, &backend),
            org: bind(version, Kind::OrgManager, config.org_mgr_address, &backend),
            backend,
            init_opts: auth,
        })
    }

    /// The same contracts with other raft flags (the service decides them after the node started).
    pub fn backend(&self) -> Arc<dyn ContractBackend> {
        self.backend.clone()
    }

    /// The `PermInterfaceSession` of a request: reads at `Pending`.
    pub fn interface_call(&self, method: &str, args: &[Value]) -> Result<Vec<Value>, String> {
        self.interf.call(Some(&pending()), method, args).map_err(err)
    }

    /// A transaction of the interface contract with the options of the caller.
    pub fn interface_transact(&self, opts: &mut TransactOpts, method: &str, args: &[Value]) -> Result<Transaction, String> {
        self.interf.transact_method(opts, method, args).map_err(err)
    }

    /// The node's own transaction settings (`Init.PermInterfSession.TransactOpts`).
    pub fn init_transact_opts(&self) -> TransactOpts {
        self.init_opts.clone()
    }

    fn init_transact(&self, method: &str, args: &[Value]) -> Result<Transaction, String> {
        let mut o = self.init_opts.clone();
        self.interf.transact_method(&mut o, method, args).map_err(err)
    }

    // ----- Init: the node's own transactions -----

    /// `SetPolicy`
    pub fn set_policy(&self, nw_admin_org: &str, nw_admin_role: &str, org_admin_role: &str) -> Result<Transaction, String> {
        self.init_transact("setPolicy", &[nw_admin_org.into(), nw_admin_role.into(), org_admin_role.into()])
    }

    /// `Init(breadth, depth)`
    pub fn init(&self, breadth: &BigInt, depth: &BigInt) -> Result<Transaction, String> {
        self.init_transact("init", &[Value::Uint(breadth.clone()), Value::Uint(depth.clone())])
    }

    /// `UpdateNetworkBootStatus`
    pub fn update_network_boot_status(&self) -> Result<Transaction, String> {
        self.init_transact("updateNetworkBootStatus", &[])
    }

    /// `AddAdminAccount`
    pub fn add_admin_account(&self, acct: &Address) -> Result<Transaction, String> {
        self.init_transact("addAdminAccount", &[Value::Address(*acct)])
    }

    /// `AddAdminNode(url)`: the V1 contract takes the URL, the V2 contract the enode id, ip, port
    /// and raft port.
    pub fn add_admin_node(&self, url: &str) -> Result<Transaction, String> {
        match self.version {
            Version::V1 => self.init_transact("addAdminNode", &[url.into()]),
            Version::V2 => {
                let (enode_id, ip, port, raft_port) = get_node_details_opt(url, self.is_raft, self.use_dns)?;
                self.init_transact("addAdminNode", &[Value::String(enode_id), Value::String(ip), uv(port as u64), uv(raft_port as u64)])
            }
        }
    }

    // ----- Init: reads -----

    /// `GetNetworkBootStatus`
    pub fn get_network_boot_status(&self) -> Result<bool, String> {
        let o = self.interface_call("getNetworkBootStatus", &[])?;
        out_bool(o.first().ok_or("no output")?)
    }

    fn count(&self, c: &BoundContract, method: &str) -> Result<BigInt, String> {
        let o = c.call(Some(&pending()), method, &[]).map_err(err)?;
        out_big(o.first().ok_or("no output")?)
    }

    /// `GetNumberOfAccounts`
    pub fn get_number_of_accounts(&self) -> Result<BigInt, String> {
        self.count(&self.acct, "getNumberOfAccounts")
    }
    /// `GetNumberOfRoles`
    pub fn get_number_of_roles(&self) -> Result<BigInt, String> {
        self.count(&self.role, "getNumberOfRoles")
    }
    /// `GetNumberOfNodes`
    pub fn get_number_of_nodes(&self) -> Result<BigInt, String> {
        self.count(&self.node, "getNumberOfNodes")
    }
    /// `GetNumberOfOrgs`
    pub fn get_number_of_orgs(&self) -> Result<BigInt, String> {
        self.count(&self.org, "getNumberOfOrgs")
    }

    fn account_of(o: &[Value]) -> Result<AccountDetails, String> {
        if o.len() != 5 {
            return Err(format!("unexpected account details output {o:?}"));
        }
        Ok(AccountDetails { account: out_addr(&o[0])?, org_id: out_string(&o[1])?, role_id: out_string(&o[2])?, status: out_big(&o[3])?, org_admin: out_bool(&o[4])? })
    }

    /// `GetAccountDetailsFromIndex`
    pub fn get_account_details_from_index(&self, index: &BigInt) -> Result<AccountDetails, String> {
        Self::account_of(&self.acct.call(Some(&pending()), "getAccountDetailsFromIndex", &[Value::Uint(index.clone())]).map_err(err)?)
    }

    /// `GetAccountDetails`
    pub fn get_account_details(&self, account: &Address) -> Result<AccountDetails, String> {
        Self::account_of(&self.acct.call(Some(&pending()), "getAccountDetails", &[Value::Address(*account)]).map_err(err)?)
    }

    fn role_of(o: &[Value]) -> Result<RoleDetails, String> {
        if o.len() != 6 {
            return Err(format!("unexpected role details output {o:?}"));
        }
        Ok(RoleDetails {
            role_id: out_string(&o[0])?,
            org_id: out_string(&o[1])?,
            access_type: out_big(&o[2])?,
            voter: out_bool(&o[3])?,
            admin: out_bool(&o[4])?,
            active: out_bool(&o[5])?,
        })
    }

    /// `GetRoleDetailsFromIndex`
    pub fn get_role_details_from_index(&self, index: &BigInt) -> Result<RoleDetails, String> {
        Self::role_of(&self.role.call(Some(&pending()), "getRoleDetailsFromIndex", &[Value::Uint(index.clone())]).map_err(err)?)
    }

    /// `GetRoleDetails(roleId, orgId)`
    pub fn get_role_details(&self, role_id: &str, org_id: &str) -> Result<RoleDetails, String> {
        Self::role_of(&self.role.call(Some(&pending()), "getRoleDetails", &[role_id.into(), org_id.into()]).map_err(err)?)
    }

    fn org_of(o: &[Value]) -> Result<OrgDetails, String> {
        if o.len() != 5 {
            return Err(format!("unexpected org details output {o:?}"));
        }
        Ok(OrgDetails {
            org_id: out_string(&o[0])?,
            parent_org_id: out_string(&o[1])?,
            ultimate_parent: out_string(&o[2])?,
            level: out_big(&o[3])?,
            status: out_big(&o[4])?,
        })
    }

    /// `GetOrgInfo(orgIndex)`
    pub fn get_org_info(&self, index: &BigInt) -> Result<OrgDetails, String> {
        Self::org_of(&self.org.call(Some(&pending()), "getOrgInfo", &[Value::Uint(index.clone())]).map_err(err)?)
    }

    /// `GetOrgDetails(orgId)`
    pub fn get_org_details(&self, org_id: &str) -> Result<OrgDetails, String> {
        Self::org_of(&self.org.call(Some(&pending()), "getOrgDetails", &[org_id.into()]).map_err(err)?)
    }

    /// `GetSubOrgIndexes`
    pub fn get_sub_org_indexes(&self, org_id: &str) -> Result<Vec<BigInt>, String> {
        let o = self.org.call(Some(&pending()), "getSubOrgIndexes", &[org_id.into()]).map_err(err)?;
        match o.first() {
            Some(Value::Slice(items)) => items.iter().map(out_big).collect(),
            other => Err(format!("unexpected sub org indexes output {other:?}")),
        }
    }

    fn node_of(&self, o: &[Value]) -> Result<NodeDetails, String> {
        match self.version {
            Version::V1 => {
                if o.len() != 3 {
                    return Err(format!("unexpected node details output {o:?}"));
                }
                Ok(NodeDetails { org_id: out_string(&o[0])?, url: out_string(&o[1])?, status: out_big(&o[2])? })
            }
            Version::V2 => {
                if o.len() != 6 {
                    return Err(format!("unexpected node details output {o:?}"));
                }
                let port = uint64_of(&out_big(&o[3])?) as u16;
                let raft = uint64_of(&out_big(&o[4])?) as u16;
                let ip = out_string(&o[2])?;
                Ok(NodeDetails { org_id: out_string(&o[0])?, url: get_node_url(&out_string(&o[1])?, &ip, port, raft, self.is_raft), status: out_big(&o[5])? })
            }
        }
    }

    /// `GetNodeDetailsFromIndex`
    pub fn get_node_details_from_index(&self, index: &BigInt) -> Result<NodeDetails, String> {
        let o = self.node.call(Some(&pending()), "getNodeDetailsFromIndex", &[Value::Uint(index.clone())]).map_err(err)?;
        self.node_of(&o)
    }

    /// `GetNodeDetails(enodeId)`. The service passes the node URL here, also in the V2 model where
    /// the contract is keyed by the enode id (as Go does).
    pub fn get_node_details(&self, enode_id: &str) -> Result<NodeDetails, String> {
        let o = self.node.call(Some(&pending()), "getNodeDetails", &[enode_id.into()]).map_err(err)?;
        self.node_of(&o)
    }

    /// `getPendingOp`
    pub fn get_pending_op(&self, org_id: &str) -> Result<PendingOp, String> {
        let o = self.interface_call("getPendingOp", &[org_id.into()])?;
        if o.len() != 4 {
            return Err(format!("unexpected pending op output {o:?}"));
        }
        Ok(PendingOp { org_id: out_string(&o[0])?, url: out_string(&o[1])?, account: out_addr(&o[2])?, op: out_big(&o[3])? })
    }

    /// V2 `connectionAllowed(enodeId, ip, port)`
    pub fn connection_allowed(&self, enode_id: &str, ip: &str, port: u16) -> Result<bool, String> {
        let o = self.interface_call("connectionAllowed", &[enode_id.into(), ip.into(), uv(port as u64)])?;
        out_bool(o.first().ok_or("no output")?)
    }

    /// V2 `transactionAllowed(sender, target, value, gasPrice, gasLimit, payload)`
    pub fn transaction_allowed(&self, sender: &Address, target: &Address, value: &U256, gas_price: &U256, gas_limit: &U256, payload: &[u8]) -> Result<bool, String> {
        let big = |u: &U256| Value::Uint(BigInt::from_bytes_be(num_bigint::Sign::Plus, &u.to_be_bytes::<32>()));
        let o = self.interface_call(
            "transactionAllowed",
            &[Value::Address(*sender), Value::Address(*target), big(value), big(gas_price), big(gas_limit), Value::Bytes(payload.to_vec())],
        )?;
        out_bool(o.first().ok_or("no output")?)
    }
}

/// `getNodeDetails(url)` of `v2/contract.go`: an empty URL gives empty details without an error.
pub fn get_node_details_opt(url: &str, is_raft: bool, use_dns: bool) -> Result<(String, String, u16, u16), String> {
    if !url.is_empty() {
        return crate::config::get_node_details(url, is_raft, use_dns);
    }
    Ok((String::new(), String::new(), 0, 0))
}

// ----- deployment (the tests and the oracle deploy the contracts as `setup()` of the Go tests) -----

/// The addresses of a deployed model (the fields of `permission-config.json`).
#[derive(Clone, Debug, Default)]
pub struct Deployed {
    pub upgr: Address,
    pub interf: Address,
    pub impl_: Address,
    pub node: Address,
    pub role: Address,
    pub acct: Address,
    pub org: Address,
    pub voter: Address,
}

/// What `setup()` of `permission_test.go` does: deploys the eight contracts, the guardian is the
/// owner of the upgradable contract, and calls `PermUpgr.init(interface, impl)`.
pub fn deploy_model(version: Version, auth: &mut TransactOpts, backend: Arc<dyn ContractBackend>, guardian: Address) -> Result<Deployed, BindError> {
    let dep = |auth: &mut TransactOpts, kind: Kind, params: &[Value]| -> Result<Address, BindError> {
        let (addr, _tx, _) = deploy_contract(auth, parsed_abi(version, kind).clone(), &bytecode(version, kind), backend.clone(), params)?;
        Ok(addr)
    };
    let a = |x: Address| Value::Address(x);
    let upgr = dep(auth, Kind::PermUpgr, &[a(guardian)])?;
    let interf = dep(auth, Kind::PermInterface, &[a(upgr)])?;
    let node = dep(auth, Kind::NodeManager, &[a(upgr)])?;
    let role = dep(auth, Kind::RoleManager, &[a(upgr)])?;
    let acct = dep(auth, Kind::AcctManager, &[a(upgr)])?;
    let org = dep(auth, Kind::OrgManager, &[a(upgr)])?;
    let voter = dep(auth, Kind::VoterManager, &[a(upgr)])?;
    let impl_ = dep(auth, Kind::PermImpl, &[a(upgr), a(org), a(role), a(acct), a(voter), a(node)])?;
    let c = bind(version, Kind::PermUpgr, upgr, &backend);
    c.transact_method(auth, "init", &[a(interf), a(impl_)])?;
    Ok(Deployed { upgr, interf, impl_, node, role, acct, org, voter })
}

/// `bind.NewKeyedTransactorWithChainID` for the tests.
pub fn guardian_opts(key: PrivateKey, chain_id: &U256) -> Result<TransactOpts, BindError> {
    new_keyed_transactor_with_chain_id(key, Some(chain_id))
}

/// Decodes the log of an event into a map keyed by the ABI argument names (`_enodeId`, ...).
pub fn unpack_event(version: Version, kind: Kind, addr: Address, event: &str, log: &Log) -> Result<BTreeMap<String, Value>, String> {
    let c = BoundContract::new(addr, parsed_abi(version, kind).clone(), None, None, None);
    let mut m = BTreeMap::new();
    c.unpack_log_into_map(&mut m, event, log).map_err(err)?;
    Ok(m)
}

pub(crate) fn map_string(m: &BTreeMap<String, Value>, k: &str) -> Result<String, String> {
    out_string(m.get(k).ok_or_else(|| format!("event field {k} missing"))?)
}
pub(crate) fn map_big(m: &BTreeMap<String, Value>, k: &str) -> Result<BigInt, String> {
    out_big(m.get(k).ok_or_else(|| format!("event field {k} missing"))?)
}
pub(crate) fn map_bool(m: &BTreeMap<String, Value>, k: &str) -> Result<bool, String> {
    out_bool(m.get(k).ok_or_else(|| format!("event field {k} missing"))?)
}
pub(crate) fn map_addr(m: &BTreeMap<String, Value>, k: &str) -> Result<Address, String> {
    out_addr(m.get(k).ok_or_else(|| format!("event field {k} missing"))?)
}
