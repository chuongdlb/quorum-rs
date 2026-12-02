//! Port of `permission/core/cache.go`: the permission data model, the four LRU caches
//! (organisations, roles, nodes, accounts) with the "populate from the contract on a miss after an
//! eviction" behaviour, and the process wide permission state (`SetQIP714BlockReached`,
//! `SetNetworkBootUpCompleted`, default access, the permission model).
//!
//! Go keeps all of this in package level variables. Here it is one [`PermissionCore`] value that
//! the node creates once and shares (`Arc`) with the permission service, the p2p permission
//! callback, the extension service (admin check) and the hooks of `quorum_core::permission`
//! ([`crate::hooks`]).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use num_bigint::BigInt;
use quorum_common::{Address, U256};
use quorum_p2p::enode::{parse_v4, ID};
use serde::{Serialize, Serializer};

use crate::lru::Lru;

// ---------------------------------------------------------------------------------------------
// enumerations (Go `uint8` types: any value can be stored, the named ones are constants)

macro_rules! u8_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$cm:meta])* $c:ident = $v:expr),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(pub u8);
        impl $name {
            $($(#[$cm])* pub const $c: $name = $name($v);)*
        }
    };
}

u8_enum!(
    /// `TransactionType`
    TransactionType {
        VALUE_TRANSFER = 0,
        CONTRACT_CALL = 1,
        CONTRACT_DEPLOY = 2,
    }
);

u8_enum!(
    /// `AccessType`: the first 4 are used by both models, the last 4 by V2 (EEA).
    AccessType {
        READ_ONLY = 0,
        TRANSACT = 1,
        CONTRACT_DEPLOY = 2,
        FULL_ACCESS = 3,
        CONTRACT_CALL = 4,
        TRANSACT_AND_CONTRACT_CALL = 5,
        TRANSACT_AND_CONTRACT_DEPLOY = 6,
        CONTRACT_CALL_AND_DEPLOY = 7,
    }
);

u8_enum!(
    /// `OrgStatus`
    OrgStatus {
        PENDING_APPROVAL = 1,
        APPROVED = 2,
        PENDING_SUSPENSION = 3,
        SUSPENDED = 4,
    }
);

u8_enum!(
    /// `NodeStatus`
    NodeStatus {
        PENDING_APPROVAL = 1,
        APPROVED = 2,
        DEACTIVATED = 3,
        BLACKLISTED = 4,
        RECOVERY_INITIATED = 5,
    }
);

u8_enum!(
    /// `AcctStatus`
    AcctStatus {
        PENDING_APPROVAL = 1,
        ACTIVE = 2,
        INACTIVE = 3,
        SUSPENDED = 4,
        BLACKLISTED = 5,
        ADMIN_REVOKED = 6,
        RECOVERY_INITIATED = 7,
        RECOVERY_COMPLETED = 8,
    }
);

/// `PermissionModelType`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionModelType {
    V1 = 0,
    V2 = 1,
    /// no permission service has been started
    Default = 2,
}

// ---------------------------------------------------------------------------------------------
// records

fn ser_level<S: Serializer>(v: &BigInt, s: S) -> Result<S::Ok, S::Error> {
    match u64::try_from(v) {
        Ok(n) => s.serialize_u64(n),
        Err(_) => s.serialize_str(&v.to_string()),
    }
}

fn ser_orgs<S: Serializer>(v: &Option<Vec<String>>, s: S) -> Result<S::Ok, S::Error> {
    // a nil Go slice is `null`, an empty one `[]`
    v.serialize(s)
}

/// `OrgInfo` (JSON as Go marshals it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OrgInfo {
    #[serde(rename = "orgId")]
    pub org_id: String,
    #[serde(rename = "fullOrgId")]
    pub full_org_id: String,
    #[serde(rename = "parentOrgId")]
    pub parent_org_id: String,
    #[serde(rename = "ultimateParent")]
    pub ultimate_parent: String,
    #[serde(serialize_with = "ser_level")]
    pub level: BigInt,
    #[serde(rename = "subOrgList", serialize_with = "ser_orgs")]
    pub sub_org_list: Option<Vec<String>>,
    pub status: OrgStatus,
}

/// `NodeInfo`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NodeInfo {
    #[serde(rename = "orgId")]
    pub org_id: String,
    pub url: String,
    pub status: NodeStatus,
}

impl NodeInfo {
    /// `ID()`: the discovery ID of the URL (all zero for a URL that does not parse).
    pub fn id(&self) -> ID {
        match parse_v4(&self.url) {
            Ok(n) => n.id(),
            Err(_) => ID([0u8; 32]),
        }
    }
}

/// `RoleInfo`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RoleInfo {
    #[serde(rename = "orgId")]
    pub org_id: String,
    #[serde(rename = "roleId")]
    pub role_id: String,
    #[serde(rename = "isVoter")]
    pub is_voter: bool,
    #[serde(rename = "isAdmin")]
    pub is_admin: bool,
    pub access: AccessType,
    pub active: bool,
}

fn ser_addr<S: Serializer>(a: &Address, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&a.to_hex())
}

/// `AccountInfo`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountInfo {
    #[serde(rename = "orgId")]
    pub org_id: String,
    #[serde(rename = "roleId")]
    pub role_id: String,
    #[serde(rename = "acctId", serialize_with = "ser_addr")]
    pub acct_id: Address,
    #[serde(rename = "isOrgAdmin")]
    pub is_org_admin: bool,
    pub status: AcctStatus,
}

/// `OrgDetailInfo`. The lists are `null` when empty in Go (nil slices): `Option` keeps that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OrgDetailInfo {
    #[serde(rename = "nodeList")]
    pub node_list: Option<Vec<NodeInfo>>,
    #[serde(rename = "roleList")]
    pub role_list: Option<Vec<RoleInfo>>,
    #[serde(rename = "acctList")]
    pub acct_list: Option<Vec<AccountInfo>>,
    #[serde(rename = "subOrgList", serialize_with = "ser_orgs")]
    pub sub_org_list: Option<Vec<String>>,
}

// ---------------------------------------------------------------------------------------------
// caches

/// `OrgCache.populateCacheFunc`
pub type OrgPopulateFn = dyn Fn(&str) -> Result<OrgInfo, String> + Send + Sync;
/// `RoleCache.populateCacheFunc`: (orgId, roleId)
pub type RolePopulateFn = dyn Fn(&str, &str) -> Result<RoleInfo, String> + Send + Sync;
/// `NodeCache.populateCacheFunc`
pub type NodePopulateFn = dyn Fn(&str) -> Result<NodeInfo, String> + Send + Sync;
/// `NodeCache.populateAndValidateFunc`: (hex node id, ultimate parent org)
pub type NodeValidateFn = dyn Fn(&str, &str) -> bool + Send + Sync;
/// `AcctCache.populateCacheFunc`
pub type AcctPopulateFn = dyn Fn(&Address) -> Result<AccountInfo, String> + Send + Sync;

const NOT_POPULATED: &str = "the cache has no function to populate it from the contract";

#[derive(Clone, PartialEq, Eq, Hash)]
struct NodeKey {
    org_id: String,
    url: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct RoleKey {
    org_id: String,
    role_id: String,
}

fn contains_key(s: &[String], e: &str) -> bool {
    s.iter().any(|a| a == e)
}

/// `OrgCache`
pub struct OrgCache {
    c: Lru<String, OrgInfo>,
    mux: Mutex<()>,
    evicted: AtomicBool,
    populate: RwLock<Option<Arc<OrgPopulateFn>>>,
}

impl OrgCache {
    /// `NewOrgCache`
    pub fn new(cache_size: usize) -> OrgCache {
        OrgCache { c: Lru::new(cache_size), mux: Mutex::new(()), evicted: AtomicBool::new(false), populate: RwLock::new(None) }
    }

    /// `PopulateCacheFunc`
    pub fn populate_cache_func(&self, f: Arc<OrgPopulateFn>) {
        *self.populate.write().unwrap() = Some(f);
    }

    fn add(&self, k: String, v: OrgInfo) {
        if self.c.add(k, v) {
            self.evicted.store(true, Ordering::SeqCst);
        }
    }

    /// `UpsertOrg`
    pub fn upsert_org(&self, org_id: &str, parent_org: &str, ultimate_parent: &str, level: BigInt, status: OrgStatus) {
        let _g = self.mux.lock().unwrap();
        let key;
        if parent_org.is_empty() {
            key = org_id.to_string();
        } else {
            key = format!("{parent_org}.{org_id}");
            if let Some(mut porg) = self.c.get(&parent_org.to_string()) {
                if !contains_key(porg.sub_org_list.as_deref().unwrap_or(&[]), &key) {
                    porg.sub_org_list.get_or_insert_with(Vec::new).push(key.clone());
                    self.add(parent_org.to_string(), porg);
                }
            }
        }
        let norg = OrgInfo {
            org_id: org_id.to_string(),
            full_org_id: key.clone(),
            parent_org_id: parent_org.to_string(),
            ultimate_parent: ultimate_parent.to_string(),
            level,
            sub_org_list: None,
            status,
        };
        self.add(key, norg);
    }

    /// `UpsertOrgWithSubOrgList`: sets `FullOrgId` of the record.
    pub fn upsert_org_with_sub_org_list(&self, rec: &mut OrgInfo) {
        let key = if rec.parent_org_id.is_empty() { rec.org_id.clone() } else { format!("{}.{}", rec.parent_org_id, rec.org_id) };
        rec.full_org_id = key.clone();
        self.add(key, rec.clone());
    }

    /// `GetOrg`
    pub fn get_org(&self, org_id: &str) -> Result<OrgInfo, String> {
        if let Some(o) = self.c.get(&org_id.to_string()) {
            return Ok(o);
        }
        // check if the org cache is evicted. if yes we need fetch the record from the contract
        if self.evicted.load(Ordering::SeqCst) {
            let f = self.populate.read().unwrap().clone().ok_or_else(|| NOT_POPULATED.to_string())?;
            let mut rec = f(org_id)?;
            self.upsert_org_with_sub_org_list(&mut rec);
            return Ok(rec);
        }
        Err("Org does not exist".to_string())
    }

    /// `GetOrgList`: oldest to newest.
    pub fn get_org_list(&self) -> Vec<OrgInfo> {
        self.c.keys().into_iter().filter_map(|k| self.c.get(&k)).collect()
    }

    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::SeqCst)
    }
}

/// `RoleCache`
pub struct RoleCache {
    c: Lru<RoleKey, RoleInfo>,
    evicted: AtomicBool,
    populate: RwLock<Option<Arc<RolePopulateFn>>>,
}

impl RoleCache {
    /// `NewRoleCache`
    pub fn new(cache_size: usize) -> RoleCache {
        RoleCache { c: Lru::new(cache_size), evicted: AtomicBool::new(false), populate: RwLock::new(None) }
    }

    pub fn populate_cache_func(&self, f: Arc<RolePopulateFn>) {
        *self.populate.write().unwrap() = Some(f);
    }

    /// `UpsertRole`
    pub fn upsert_role(&self, org_id: &str, role: &str, voter: bool, admin: bool, access: AccessType, active: bool) {
        let key = RoleKey { org_id: org_id.to_string(), role_id: role.to_string() };
        let rec = RoleInfo { org_id: org_id.to_string(), role_id: role.to_string(), is_voter: voter, is_admin: admin, access, active };
        if self.c.add(key, rec) {
            self.evicted.store(true, Ordering::SeqCst);
        }
    }

    /// `GetRole`
    pub fn get_role(&self, org_id: &str, role_id: &str) -> Result<RoleInfo, String> {
        let key = RoleKey { org_id: org_id.to_string(), role_id: role_id.to_string() };
        if let Some(r) = self.c.get(&key) {
            return Ok(r);
        }
        if self.evicted.load(Ordering::SeqCst) {
            let f = self.populate.read().unwrap().clone().ok_or_else(|| NOT_POPULATED.to_string())?;
            let rec = f(org_id, role_id)?;
            self.upsert_role(&rec.org_id, &rec.role_id, rec.is_voter, rec.is_admin, rec.access, rec.active);
            return Ok(rec);
        }
        Err("Invalid role".to_string())
    }

    /// `GetRoleList`
    pub fn get_role_list(&self) -> Vec<RoleInfo> {
        self.c.keys().into_iter().filter_map(|k| self.c.get(&k)).collect()
    }

    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::SeqCst)
    }
}

/// `NodeCache`
pub struct NodeCache {
    c: Lru<NodeKey, NodeInfo>,
    evicted: AtomicBool,
    populate: RwLock<Option<Arc<NodePopulateFn>>>,
    validate: RwLock<Option<Arc<NodeValidateFn>>>,
}

impl NodeCache {
    /// `NewNodeCache`
    pub fn new(cache_size: usize) -> NodeCache {
        NodeCache { c: Lru::new(cache_size), evicted: AtomicBool::new(false), populate: RwLock::new(None), validate: RwLock::new(None) }
    }

    /// `PopulateValidateFunc`
    pub fn populate_validate_func(&self, f: Arc<NodeValidateFn>) {
        *self.validate.write().unwrap() = Some(f);
    }

    pub fn populate_cache_func(&self, f: Arc<NodePopulateFn>) {
        *self.populate.write().unwrap() = Some(f);
    }

    /// `UpsertNode`
    pub fn upsert_node(&self, org_id: &str, url: &str, status: NodeStatus) {
        let key = NodeKey { org_id: org_id.to_string(), url: url.to_string() };
        if self.c.add(key, NodeInfo { org_id: org_id.to_string(), url: url.to_string(), status }) {
            self.evicted.store(true, Ordering::SeqCst);
        }
    }

    /// `GetNodeByUrl`
    pub fn get_node_by_url(&self, url: &str) -> Result<NodeInfo, String> {
        for k in self.c.keys() {
            if k.url == url {
                if let Some(v) = self.c.get(&k) {
                    return Ok(v);
                }
            }
        }
        // check if the node cache is evicted. if yes we need fetch the record from the contract
        if self.evicted.load(Ordering::SeqCst) {
            let f = self.populate.read().unwrap().clone().ok_or_else(|| NOT_POPULATED.to_string())?;
            let rec = f(url)?;
            self.upsert_node(&rec.org_id, &rec.url, rec.status);
            return Ok(rec);
        }
        Err("Node does not exist".to_string())
    }

    fn source_list(&self) -> Vec<NodeInfo> {
        self.c.keys().into_iter().filter_map(|k| self.c.get(&k)).collect()
    }

    /// `GetNodeList`
    pub fn get_node_list(&self) -> Vec<NodeInfo> {
        self.source_list()
    }

    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::SeqCst)
    }
}

/// `AcctCache`
pub struct AcctCache {
    c: Lru<Address, AccountInfo>,
    evicted: AtomicBool,
    populate: RwLock<Option<Arc<AcctPopulateFn>>>,
}

impl AcctCache {
    /// `NewAcctCache`
    pub fn new(cache_size: usize) -> AcctCache {
        AcctCache { c: Lru::new(cache_size), evicted: AtomicBool::new(false), populate: RwLock::new(None) }
    }

    pub fn populate_cache_func(&self, f: Arc<AcctPopulateFn>) {
        *self.populate.write().unwrap() = Some(f);
    }

    /// `UpsertAccount`
    pub fn upsert_account(&self, org_id: &str, role: &str, acct: Address, org_admin: bool, status: AcctStatus) {
        let rec = AccountInfo { org_id: org_id.to_string(), role_id: role.to_string(), acct_id: acct, is_org_admin: org_admin, status };
        if self.c.add(acct, rec) {
            self.evicted.store(true, Ordering::SeqCst);
        }
    }

    /// `GetAccount`: `Ok(None)` is Go's `(nil, nil)`.
    pub fn get_account(&self, acct: &Address) -> Result<Option<AccountInfo>, String> {
        if let Some(v) = self.c.get(acct) {
            return Ok(Some(v));
        }
        // check if the account cache is evicted. if yes we need fetch the record from the contract
        if self.evicted.load(Ordering::SeqCst) {
            let f = self.populate.read().unwrap().clone().ok_or_else(|| NOT_POPULATED.to_string())?;
            let rec = f(acct)?;
            self.upsert_account(&rec.org_id, &rec.role_id, rec.acct_id, rec.is_org_admin, rec.status);
            return Ok(Some(rec));
        }
        Ok(None)
    }

    /// `GetAcctList`
    pub fn get_acct_list(&self) -> Vec<AccountInfo> {
        self.c.keys().into_iter().filter_map(|k| self.c.get(&k)).collect()
    }

    /// `GetAcctListOrg`
    pub fn get_acct_list_org(&self, org_id: &str) -> Vec<AccountInfo> {
        self.get_acct_list().into_iter().filter(|a| a.org_id == org_id).collect()
    }

    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::SeqCst)
    }

    fn keys(&self) -> Vec<Address> {
        self.c.keys()
    }

    fn get_promote(&self, k: &Address) -> Option<AccountInfo> {
        self.c.get(k)
    }
}

// ---------------------------------------------------------------------------------------------
// the permission state

/// `PermissionTransactionAllowedFunc`
pub type TransactionAllowedFn = dyn Fn(&Address, &Address, &U256, &U256, &U256, &[u8], TransactionType) -> Result<(), String> + Send + Sync;

/// `GetNodeUrl`
pub fn get_node_url(enode_id: &str, ip: &str, port: u16, raftport: u16, is_raft: bool) -> String {
    let ip = ip.trim_matches('\0');
    if is_raft {
        return format!("enode://{enode_id}@{ip}:{port}?discport=0&raftport={raftport}");
    }
    format!("enode://{enode_id}@{ip}:{port}?discport=0")
}

/// The package level state of Go's `permission/core` and the four caches.
pub struct PermissionCore {
    sync_started: AtomicBool,
    default_access: AtomicU8,
    qip714_block_reached: AtomicBool,
    network_boot_up_completed: AtomicBool,
    network_admin_role: RwLock<String>,
    org_admin_role: RwLock<String>,
    model: AtomicU8,
    transaction_allowed: RwLock<Option<Arc<TransactionAllowedFn>>>,
    org: RwLock<Arc<OrgCache>>,
    node: RwLock<Arc<NodeCache>>,
    role: RwLock<Arc<RoleCache>>,
    acct: RwLock<Arc<AcctCache>>,
}

impl Default for PermissionCore {
    fn default() -> Self {
        PermissionCore::new()
    }
}

impl PermissionCore {
    /// The state of a node on which no permission service has run: the permission model is
    /// `Default`, permissions are not enabled, the default access is full access. The caches have
    /// the default sizes of `params` (Go leaves them nil until `populateInitPermissions`).
    pub fn new() -> PermissionCore {
        PermissionCore {
            sync_started: AtomicBool::new(false),
            default_access: AtomicU8::new(AccessType::FULL_ACCESS.0),
            qip714_block_reached: AtomicBool::new(false),
            network_boot_up_completed: AtomicBool::new(false),
            network_admin_role: RwLock::new(String::new()),
            org_admin_role: RwLock::new(String::new()),
            model: AtomicU8::new(PermissionModelType::Default as u8),
            transaction_allowed: RwLock::new(None),
            org: RwLock::new(Arc::new(OrgCache::new(quorum_params::DEFAULT_ORGCACHE_SIZE))),
            node: RwLock::new(Arc::new(NodeCache::new(quorum_params::DEFAULT_NODECACHE_SIZE))),
            role: RwLock::new(Arc::new(RoleCache::new(quorum_params::DEFAULT_ROLECACHE_SIZE))),
            acct: RwLock::new(Arc::new(AcctCache::new(quorum_params::DEFAULT_ACCOUNTCACHE_SIZE))),
        }
    }

    // ----- the caches (`OrgInfoMap`, `NodeInfoMap`, `RoleInfoMap`, `AcctInfoMap`) -----

    pub fn org_info_map(&self) -> Arc<OrgCache> {
        self.org.read().unwrap().clone()
    }
    pub fn node_info_map(&self) -> Arc<NodeCache> {
        self.node.read().unwrap().clone()
    }
    pub fn role_info_map(&self) -> Arc<RoleCache> {
        self.role.read().unwrap().clone()
    }
    pub fn acct_info_map(&self) -> Arc<AcctCache> {
        self.acct.read().unwrap().clone()
    }
    /// `pcore.OrgInfoMap = NewOrgCache(..)`
    pub fn set_org_info_map(&self, c: OrgCache) {
        *self.org.write().unwrap() = Arc::new(c);
    }
    pub fn set_node_info_map(&self, c: NodeCache) {
        *self.node.write().unwrap() = Arc::new(c);
    }
    pub fn set_role_info_map(&self, c: RoleCache) {
        *self.role.write().unwrap() = Arc::new(c);
    }
    pub fn set_acct_info_map(&self, c: AcctCache) {
        *self.acct.write().unwrap() = Arc::new(c);
    }

    // ----- flags -----

    /// `SetSyncStatus`: a sync cycle has started (the downloader or raft snapshot hook).
    pub fn set_sync_status(&self) {
        self.sync_started.store(true, Ordering::SeqCst);
    }

    /// `GetSyncStatus`
    pub fn get_sync_status(&self) -> bool {
        self.sync_started.load(Ordering::SeqCst)
    }

    /// `setDefaultAccess`: sets default access to read only
    fn set_default_access(&self) {
        if self.permissions_enabled() {
            self.default_access.store(AccessType::READ_ONLY.0, Ordering::SeqCst);
        }
    }

    /// `SetQIP714BlockReached`
    pub fn set_qip714_block_reached(&self) {
        self.qip714_block_reached.store(true, Ordering::SeqCst);
        self.set_default_access();
    }

    /// `SetNetworkBootUpCompleted`
    pub fn set_network_boot_up_completed(&self) {
        self.network_boot_up_completed.store(true, Ordering::SeqCst);
        self.set_default_access();
    }

    /// `PermissionsEnabled`: V2 is enabled by the QIP714 block alone, V1 also needs the network
    /// boot up to be completed.
    pub fn permissions_enabled(&self) -> bool {
        if self.permission_model() == PermissionModelType::V2 {
            self.qip714_block_reached.load(Ordering::SeqCst)
        } else {
            self.qip714_block_reached.load(Ordering::SeqCst) && self.network_boot_up_completed.load(Ordering::SeqCst)
        }
    }

    /// `PermissionModel`
    pub fn permission_model(&self) -> PermissionModelType {
        match self.model.load(Ordering::SeqCst) {
            0 => PermissionModelType::V1,
            1 => PermissionModelType::V2,
            _ => PermissionModelType::Default,
        }
    }

    /// `SetDefaults`: the network admin and org admin role names and the permission model.
    pub fn set_defaults(&self, nw_role_id: &str, oa_role_id: &str, permission_v2: bool) {
        *self.network_admin_role.write().unwrap() = nw_role_id.to_string();
        *self.org_admin_role.write().unwrap() = oa_role_id.to_string();
        let m = if permission_v2 { PermissionModelType::V2 } else { PermissionModelType::V1 };
        self.model.store(m as u8, Ordering::SeqCst);
    }

    /// `GetDefaults`
    pub fn get_defaults(&self) -> (String, String, AccessType) {
        (self.network_admin_role.read().unwrap().clone(), self.org_admin_role.read().unwrap().clone(), AccessType(self.default_access.load(Ordering::SeqCst)))
    }

    /// `IsV2Permission`
    pub fn is_v2_permission(&self) -> bool {
        self.permission_model() == PermissionModelType::V2
    }

    /// `PermissionTransactionAllowedFunc = f`
    pub fn set_transaction_allowed_func(&self, f: Option<Arc<TransactionAllowedFn>>) {
        *self.transaction_allowed.write().unwrap() = f;
    }

    // ----- decisions -----

    /// `GetAcctAccess`: the access type of an account; the default access when the account is not
    /// found, is not active, or its organisation or role is not active.
    pub fn get_acct_access(&self, acct_id: &Address) -> AccessType {
        let (nw_role, org_role, default_access) = self.get_defaults();
        let accts = self.acct_info_map();
        // check if the org status is fine to do the transaction
        if let Ok(Some(a)) = accts.get_account(acct_id) {
            if a.status == AcctStatus::ACTIVE {
                // get the org details and ultimate org details. check org status
                // if the org is not approved or pending suspension
                if self.check_if_org_active(&a.org_id) {
                    if a.role_id == nw_role || a.role_id == org_role {
                        return AccessType::FULL_ACCESS;
                    }
                    let roles = self.role_info_map();
                    if let Ok(r) = roles.get_role(&a.org_id, &a.role_id) {
                        if r.active {
                            return r.access;
                        }
                    }
                    if let Ok(o) = self.org_info_map().get_org(&a.org_id) {
                        if let Ok(r) = roles.get_role(&o.ultimate_parent, &a.role_id) {
                            if r.active {
                                return r.access;
                            }
                        }
                    }
                }
            }
        }
        default_access
    }

    /// `checkIfOrgActive`
    pub(crate) fn check_if_org_active(&self, org_id: &str) -> bool {
        let orgs = self.org_info_map();
        if let Ok(o) = orgs.get_org(org_id) {
            if o.status != OrgStatus::SUSPENDED {
                return match orgs.get_org(&o.ultimate_parent) {
                    Err(_) => true,
                    Ok(u) => u.status != OrgStatus::SUSPENDED,
                };
            }
        }
        false
    }

    /// `CheckIfAdminAccount`: whether the account is linked to an org admin or network admin
    /// role; every account is an admin while permissions are not enabled.
    pub fn check_if_admin_account(&self, acct_id: &Address) -> bool {
        if !self.permissions_enabled() {
            return true;
        }
        let (nw_role, org_role, _) = self.get_defaults();
        if let Ok(Some(a)) = self.acct_info_map().get_account(acct_id) {
            if a.status == AcctStatus::ACTIVE && self.check_if_org_active(&a.org_id) {
                if a.role_id == nw_role || a.role_id == org_role {
                    return true;
                }
                let roles = self.role_info_map();
                if let Ok(r) = roles.get_role(&a.org_id, &a.role_id) {
                    if r.active && r.is_admin {
                        return true;
                    }
                }
                if let Ok(o) = self.org_info_map().get_org(&a.org_id) {
                    if let Ok(r) = roles.get_role(&o.ultimate_parent, &a.role_id) {
                        if r.active && r.is_admin {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// `ValidateNodeForTxn`: validates if the account can transact from the current node. Called
    /// by the API backend before a transaction is accepted from the RPC
    /// (`cannot send transaction from this node`).
    ///
    /// Go calls a populate function after a node cache eviction that dereferences nil on every
    /// path where it would return true (`populateNodeCacheAndValidate`); here the cache is
    /// consulted through the validate callback, which the permission service sets to a function
    /// that reads the node list from the contract and answers truthfully.
    pub fn validate_node_for_txn(&self, node_id: &ID, from: &Address) -> bool {
        if !self.permissions_enabled() || node_id.0 == [0u8; 32] {
            return true;
        }
        let ac = match self.acct_info_map().get_account(from) {
            Ok(Some(a)) => a,
            // `ac, _ := ..; if ac == nil { return true }`
            _ => return true,
        };
        let orgs = self.org_info_map();
        let ac_org = match orgs.get_org(&ac.org_id) {
            Ok(o) => o,
            Err(_) => return false,
        };
        let nodes = self.node_info_map();
        // scan through the node list and validate
        for n in nodes.source_list() {
            let org = match orgs.get_org(&n.org_id) {
                Ok(o) => o,
                Err(_) => return false,
            };
            if org.ultimate_parent == ac_org.ultimate_parent && n.id() == *node_id && n.status == NodeStatus::APPROVED {
                return true;
            }
        }
        if nodes.is_evicted() {
            let f = nodes.validate.read().unwrap().clone();
            if let Some(f) = f {
                return f(&hex_id(node_id), &ac_org.ultimate_parent);
            }
        }
        false
    }

    /// `GetAcctListRole`: the accounts with the role in the org or in its sub orgs. Go returns nil
    /// as soon as the org of an account cannot be found.
    pub fn get_acct_list_role(&self, org_id: &str, role_id: &str) -> Vec<AccountInfo> {
        let accts = self.acct_info_map();
        let orgs = self.org_info_map();
        let mut out = vec![];
        for k in accts.keys() {
            let vp = match accts.get_promote(&k) {
                Some(v) => v,
                None => continue,
            };
            let org_rec = match orgs.get_org(&vp.org_id) {
                Ok(o) => o,
                Err(_) => return vec![],
            };
            if vp.role_id == role_id && (vp.org_id == org_id || org_rec.ultimate_parent == org_id) {
                out.push(vp);
            }
        }
        out
    }

    /// `IsTransactionAllowed`: `Ok` while the permissions are not enabled; otherwise the answer of
    /// the function the permission service installed.
    pub fn is_transaction_allowed(
        &self,
        from: &Address,
        to: &Address,
        value: &U256,
        gas_price: &U256,
        gas_limit: &U256,
        payload: &[u8],
        tx_type: TransactionType,
    ) -> Result<(), String> {
        // if we have not reached QIP714 block return full access
        if !self.permissions_enabled() {
            return Ok(());
        }
        let f = self.transaction_allowed.read().unwrap().clone();
        match f {
            Some(f) => f(from, to, value, gas_price, gas_limit, payload, tx_type),
            // Go calls a nil function value (a panic)
            None => Err("permission service is not ready".to_string()),
        }
    }

    /// `CheckAccountPermission` (`permission/core/permissions.go`): classifies the transaction and
    /// asks [`PermissionCore::is_transaction_allowed`]. `data: None` is Go's nil slice (a value
    /// transfer), `Some(&[])` an empty, non-nil payload (a contract call).
    pub fn check_account_permission(&self, from: &Address, to: Option<&Address>, value: &U256, data: Option<&[u8]>, gas: u64, gas_price: &U256) -> Result<(), String> {
        let tx_type = match (to, data) {
            (None, _) => TransactionType::CONTRACT_DEPLOY,
            (Some(_), Some(_)) => TransactionType::CONTRACT_CALL,
            (Some(_), None) => TransactionType::VALUE_TRANSFER,
        };
        let to_acct = to.copied().unwrap_or_default();
        self.is_transaction_allowed(from, &to_acct, value, gas_price, &U256::from(gas), data.unwrap_or(&[]), tx_type)
    }
}

/// `enode.ID.String()`: the 32 byte ID in lower case hex.
pub fn hex_id(id: &ID) -> String {
    id.0.iter().map(|b| format!("{b:02x}")).collect()
}

impl quorum_extension::AdminChecker for PermissionCore {
    fn check_if_admin_account(&self, acct: &Address) -> bool {
        PermissionCore::check_if_admin_account(self, acct)
    }
}
