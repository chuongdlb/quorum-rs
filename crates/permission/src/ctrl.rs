//! `permission/permission.go`, `permission/backend.go` and `permission/connection.go`: the
//! permission service (`PermissionCtrl`): start up, bootstrap of a new network from
//! `permission-config.json`, population of the caches from the contracts, the QIP714 monitor, the
//! transaction and connection checks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::time::Duration;

use num_bigint::BigInt;
use quorum_accounts::abi::bind::{new_wallet_transactor, ContractBackend, TransactOpts};
use quorum_accounts::{Account, Manager};
use quorum_common::{Address, U256};
use quorum_core::blockchain::BlockChain;
use quorum_ethapi::args::SendTxArgs;
use quorum_p2p::enode::{parse_v4, Node};
use quorum_p2p::server::IsNodePermissionedFn;

use crate::config::*;
use crate::contracts::{int64_of, uint64_of, Contracts, Version};
use crate::core::*;
use crate::node::{PermissionNode, Stop};

/// default gas limit to use if not passed in sendTxArgs
pub const DEFAULT_GAS_LIMIT: u64 = 4_712_384;

/// What exists once the node is up: `ethClnt`, `eth`, `isRaft` and `contract`.
pub(crate) struct Runtime {
    pub backend: Arc<dyn ContractBackend>,
    pub chain: Arc<BlockChain>,
    pub accounts: Arc<Manager>,
    pub contracts: Arc<Contracts>,
}

/// Go `PermissionCtrl`.
pub struct PermissionCtrl {
    pub(crate) node: Arc<dyn PermissionNode>,
    pub(crate) core: Arc<PermissionCore>,
    /// `permConfig`
    pub(crate) config: PermissionConfig,
    pub(crate) version: Version,
    pub(crate) use_dns: bool,
    pub(crate) chain_id: Option<U256>,
    pub(crate) is_raft: AtomicBool,
    /// `permissionService != nil`: set by `after_start` once the permission functions are installed
    pub(crate) registered: AtomicBool,
    pub(crate) rt: RwLock<Option<Arc<Runtime>>>,
    pub(crate) stop: Stop,
    /// `errorChan`: the result of `asyncStart`
    started: Arc<(Mutex<Option<Result<(), String>>>, Condvar)>,
    me: Weak<PermissionCtrl>,
}

impl PermissionCtrl {
    /// `NewQuorumPermissionCtrl`: creates the service for the configuration. Nothing runs yet;
    /// the node registers [`PermissionCtrl::api`], calls [`PermissionCtrl::start`] when the node
    /// starts and [`PermissionCtrl::after_start`] when the Ethereum service is up, and
    /// [`PermissionCtrl::stop`] on shutdown.
    pub fn new(node: Arc<dyn PermissionNode>, core: Arc<PermissionCore>, config: PermissionConfig, use_dns: bool, chain_id: Option<U256>) -> Result<Arc<PermissionCtrl>, String> {
        let version = match config.permissions_model.as_str() {
            PERMISSION_V2 => Version::V2,
            PERMISSION_V1 => Version::V1,
            _ => return Err("permission: invalid permissions model passed".to_string()),
        };
        log::info!("permission service: using {} permissions model", config.permissions_model);
        Ok(Arc::new_cyclic(|me| PermissionCtrl {
            node,
            core,
            config,
            version,
            use_dns,
            chain_id,
            is_raft: AtomicBool::new(false),
            registered: AtomicBool::new(false),
            rt: RwLock::new(None),
            stop: Stop::new(),
            started: Arc::new((Mutex::new(None), Condvar::new())),
            me: me.clone(),
        }))
    }

    pub fn config(&self) -> &PermissionConfig {
        &self.config
    }

    pub fn core(&self) -> &Arc<PermissionCore> {
        &self.core
    }

    /// `IsV2Permission`
    pub fn is_v2_permission(&self) -> bool {
        self.config.permissions_model == PERMISSION_V2
    }

    pub fn version(&self) -> Version {
        self.version
    }

    /// `isRaft` (set by `asyncStart` from the chain configuration).
    pub fn is_raft(&self) -> bool {
        self.is_raft.load(Ordering::SeqCst)
    }

    pub fn set_is_raft(&self, v: bool) {
        self.is_raft.store(v, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn runtime_for_tests(&self) -> Arc<Runtime> {
        self.runtime().unwrap()
    }

    pub(crate) fn runtime(&self) -> Result<Arc<Runtime>, String> {
        self.rt.read().unwrap().clone().ok_or_else(|| "permission service is not started".to_string())
    }

    /// `Start`: the dependencies (Ethereum service, in-process RPC, block synchronisation) are
    /// awaited on a thread; [`PermissionCtrl::after_start`] collects the result.
    pub fn start(self: &Arc<Self>) {
        log::info!("permission service: starting");
        let me = self.clone();
        std::thread::spawn(move || {
            log::info!("permission service: starting async");
            let r = me.async_start();
            let (m, cv) = &*me.started;
            *m.lock().unwrap() = Some(r);
            cv.notify_all();
        });
    }

    /// `Stop`: ends every wait and watcher of the service.
    pub fn stop(&self) {
        log::info!("permission service: stopping");
        self.stop.signal();
        log::info!("permission service: stopped");
    }

    /// `asyncStart`
    fn async_start(self: &Arc<Self>) -> Result<(), String> {
        // will be blocked here until Node is up and the in-process RPC server is ready
        if !self.node.wait_ready(&self.stop) {
            return Err("dependent ethereum service not started".to_string());
        }
        // for cases where the node is joining an existing network, permission service can be
        // brought up only after block syncing is complete
        log::debug!("permission service: waiting for downloader");
        loop {
            if self.core.get_sync_status() && !self.node.downloader_synchronising() {
                break;
            }
            if self.stop.wait(Duration::from_millis(10)) {
                break;
            }
        }
        let backend = self.node.contract_backend().map_err(|e| format!("unable to create rpc client: {e}"))?;
        let chain = self.node.blockchain();
        let cfg = chain.config().clone();
        self.set_is_raft(cfg.istanbul.is_none() && cfg.ibft.is_none() && cfg.qbft.is_none() && cfg.clique.is_none());
        self.update_backend(backend, chain, self.node.account_manager())
    }

    /// `updateBackEnd` (and the assignments of `asyncStart`): installs the client, the chain and
    /// the contract bindings. The tests of Go set these fields directly.
    pub fn update_backend(&self, backend: Arc<dyn ContractBackend>, chain: Arc<BlockChain>, accounts: Arc<Manager>) -> Result<(), String> {
        let contracts = Contracts::new(self.version, &self.config, backend.clone(), self.node.node_key(), self.chain_id, self.is_raft(), self.use_dns)?;
        *self.rt.write().unwrap() = Some(Arc::new(Runtime { backend, chain, accounts, contracts: Arc::new(contracts) }));
        Ok(())
    }

    /// Marks the asynchronous start as done (what `asyncStart` does at its end); for callers that
    /// installed the backend with [`PermissionCtrl::update_backend`] themselves.
    pub fn mark_started(&self) {
        let (m, cv) = &*self.started;
        *m.lock().unwrap() = Some(Ok(()));
        cv.notify_all();
    }

    /// `AfterStart`: to be called after the node has started its services. Waits for the
    /// asynchronous start, binds the contracts, populates the caches (bootstrapping a new network
    /// from the configuration first when the contracts are not initialised), installs the
    /// permission check, and starts the watchers of the contract events and of the QIP714 block.
    pub fn after_start(self: &Arc<Self>) -> Result<(), String> {
        log::debug!("permission service: binding contracts");
        // capture any error happened during asyncStart; also wait here if asyncStart is not done
        {
            let (m, cv) = &*self.started;
            let mut g = m.lock().unwrap();
            while g.is_none() {
                if self.stop.is_stopped() {
                    return Err("permission service stopped".to_string());
                }
                g = cv.wait_timeout(g, Duration::from_millis(50)).unwrap().0;
            }
            if let Some(Err(e)) = g.as_ref() {
                return Err(e.clone());
            }
        }

        // populate the initial list of permissioned nodes and account accesses
        self.populate_init_permissions(
            quorum_params::DEFAULT_ORGCACHE_SIZE,
            quorum_params::DEFAULT_ROLECACHE_SIZE,
            quorum_params::DEFAULT_NODECACHE_SIZE,
            quorum_params::DEFAULT_ACCOUNTCACHE_SIZE,
        )
        .map_err(|e| format!("populateInitPermissions failed: {e}"))?;

        // set the function point for transaction allowed check
        let me = self.me.clone();
        self.core.set_transaction_allowed_func(Some(Arc::new(move |from, to, value, gas_price, gas_limit, payload, tt| match me.upgrade() {
            Some(c) => c.is_transaction_allowed(from, to, value, gas_price, gas_limit, payload, tt),
            None => Err("permission service is gone".to_string()),
        })));

        self.registered.store(true, Ordering::SeqCst);

        // set the default access to ReadOnly
        self.core.set_defaults(&self.config.nw_admin_role, &self.config.org_admin_role, self.is_v2_permission());
        self.monitor_qip714_block()?;
        crate::watch::manage_org_permissions(self)?;
        crate::watch::manage_node_permissions(self)?;
        crate::watch::manage_role_permissions(self)?;
        crate::watch::manage_account_permissions(self)?;
        log::info!("permission service: is now ready");
        Ok(())
    }

    /// `monitorQIP714Block`: monitors QIP714Block and sets the default access.
    fn monitor_qip714_block(self: &Arc<Self>) -> Result<(), String> {
        let rt = self.runtime()?;
        let cfg = rt.chain.config().clone();
        // if QIP714block is not given, set the default access to readonly
        if cfg.qip714_block.is_none() || cfg.is_qip714(&rt.chain.current_block().number()) {
            self.core.set_qip714_block_reached();
            return Ok(());
        }
        // QIP714block is given, monitor block count
        let sub = rt.chain.subscribe_chain_head_event();
        let (rx, sub) = match sub {
            Some(s) => s,
            None => return Ok(()),
        };
        let core = self.core.clone();
        let stop = self.stop.clone();
        std::thread::spawn(move || {
            let _sub = sub;
            loop {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(head) => {
                        if cfg.is_qip714(&head.block.number()) {
                            core.set_qip714_block_reached();
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if stop.is_stopped() {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Ok(())
    }

    /// `instantiateCache`: (re)creates the four caches with the functions that populate them from
    /// the contracts.
    fn instantiate_cache(&self, org_size: usize, role_size: usize, node_size: usize, acct_size: usize) {
        let org = OrgCache::new(org_size);
        let me = self.me.clone();
        org.populate_cache_func(Arc::new(move |id| me.upgrade().ok_or("permission service is gone")?.populate_org_to_cache(id)));
        self.core.set_org_info_map(org);

        let role = RoleCache::new(role_size);
        let me = self.me.clone();
        role.populate_cache_func(Arc::new(move |org, role| me.upgrade().ok_or("permission service is gone")?.populate_role_to_cache(org, role)));
        self.core.set_role_info_map(role);

        let node = NodeCache::new(node_size);
        let me = self.me.clone();
        node.populate_cache_func(Arc::new(move |url| me.upgrade().ok_or("permission service is gone")?.populate_node_cache(url)));
        let me = self.me.clone();
        node.populate_validate_func(Arc::new(move |id, ult| me.upgrade().map_or(false, |c| c.populate_node_cache_and_validate(id, ult))));
        self.core.set_node_info_map(node);

        let acct = AcctCache::new(acct_size);
        let me = self.me.clone();
        acct.populate_cache_func(Arc::new(move |a| me.upgrade().ok_or("permission service is gone")?.populate_account_to_cache(a)));
        self.core.set_acct_info_map(acct);
    }

    /// `populateInitPermissions`: checks the initial network boot status and, if the network has
    /// not been booted, populates the permissions model with the details from
    /// permission-config.json.
    pub fn populate_init_permissions(self: &Arc<Self>, org_size: usize, role_size: usize, node_size: usize, acct_size: usize) -> Result<(), String> {
        self.instantiate_cache(org_size, role_size, node_size, acct_size);
        let rt = self.runtime()?;
        let initialized = rt.contracts.get_network_boot_status().map_err(|e| {
            // handle the scenario of no contract code.
            log::warn!("Failed to retrieve network boot status err={e}");
            e
        })?;
        if !initialized {
            if let Err(e) = crate::watch::monitor_network_boot_up(self) {
                log::error!("{e}");
            }
            self.bootup_network()?;
        } else {
            // populate orgs, nodes, roles and accounts from contract
            self.populate_orgs_from_contract()?;
            self.populate_nodes_from_contract()?;
            self.populate_roles_from_contract()?;
            self.populate_accounts_from_contract()?;
            self.core.set_network_boot_up_completed();
        }
        Ok(())
    }

    /// `bootupNetwork`: initialises the permissions model and populates the initial values.
    fn bootup_network(&self) -> Result<(), String> {
        let rt = self.runtime()?;
        let c = &rt.contracts;
        let cfg = &self.config;
        c.set_policy(&cfg.nw_admin_org, &cfg.nw_admin_role, &cfg.org_admin_role).map_err(|e| {
            log::error!("bootupNetwork SetPolicy failed err={e}");
            e
        })?;
        let zero = BigInt::from(0);
        c.init(cfg.sub_org_breadth.as_ref().unwrap_or(&zero), cfg.sub_org_depth.as_ref().unwrap_or(&zero)).map_err(|e| {
            log::error!("bootupNetwork init failed err={e}");
            e
        })?;

        let orgs = self.core.org_info_map();
        orgs.upsert_org(&cfg.nw_admin_org, "", &cfg.nw_admin_org, BigInt::from(1), OrgStatus::APPROVED);
        self.core.role_info_map().upsert_role(&cfg.nw_admin_org, &cfg.nw_admin_role, true, true, AccessType::FULL_ACCESS, true);
        // populate the initial Node list from static-nodes.json
        self.populate_static_nodes_to_contract(c)?;
        // populate initial account access to full access
        for a in cfg.accounts.as_deref().unwrap_or(&[]) {
            c.add_admin_account(a).map_err(|e| {
                log::warn!("Error adding permission initial account list err={e} account={}", a.hex());
                e
            })?;
            self.core.acct_info_map().upsert_account(&cfg.nw_admin_org, &cfg.nw_admin_role, *a, true, AcctStatus::ACTIVE);
        }
        // update network status to boot completed
        c.update_network_boot_status().map_err(|e| {
            log::warn!("Failed to udpate network boot status err={e}");
            log::error!("failed to updated network boot status error={e}");
            e
        })?;
        Ok(())
    }

    /// `populateStaticNodesToContract`: reads the node list from static-nodes.json and populates
    /// it into the contract.
    fn populate_static_nodes_to_contract(&self, c: &Contracts) -> Result<(), String> {
        for node in self.node.static_nodes() {
            // Static peers may be named by DNS (KNOWN-ISSUES.md #2); the permission
            // contract needs the concrete address, resolved here explicitly (not in
            // Node::ip(), which never does blocking DNS).
            let ip = node_ip_string(&node);
            let url = get_node_url(&node.enode_id(), &ip, node.tcp(), node.raft_port(), self.is_raft());
            c.add_admin_node(&url).map_err(|e| {
                log::warn!("Failed to propose node err={e} enode={}", node.enode_id());
                e
            })?;
            self.core.node_info_map().upsert_node(&self.config.nw_admin_org, &url, NodeStatus::APPROVED);
        }
        Ok(())
    }

    /// `populateAccountsFromContract`
    fn populate_accounts_from_contract(&self) -> Result<(), String> {
        let c = self.runtime()?.contracts.clone();
        let n = uint64_of(&c.get_number_of_accounts()?);
        for k in 0..n {
            if let Ok(a) = c.get_account_details_from_index(&BigInt::from(k)) {
                self.core.acct_info_map().upsert_account(&a.org_id, &a.role_id, a.account, a.org_admin, AcctStatus(int64_of(&a.status) as u8));
            }
        }
        Ok(())
    }

    /// `populateRolesFromContract`
    fn populate_roles_from_contract(&self) -> Result<(), String> {
        let c = self.runtime()?.contracts.clone();
        let n = uint64_of(&c.get_number_of_roles()?);
        for k in 0..n {
            if let Ok(r) = c.get_role_details_from_index(&BigInt::from(k)) {
                self.core.role_info_map().upsert_role(&r.org_id, &r.role_id, r.voter, r.admin, AccessType(int64_of(&r.access_type) as u8), r.active);
            }
        }
        Ok(())
    }

    /// `populateNodesFromContract`
    fn populate_nodes_from_contract(&self) -> Result<(), String> {
        let c = self.runtime()?.contracts.clone();
        let n = uint64_of(&c.get_number_of_nodes()?);
        for k in 0..n {
            if let Ok(d) = c.get_node_details_from_index(&BigInt::from(k)) {
                self.core.node_info_map().upsert_node(&d.org_id, &d.url, NodeStatus(int64_of(&d.status) as u8));
            }
        }
        Ok(())
    }

    /// `populateOrgsFromContract`
    fn populate_orgs_from_contract(&self) -> Result<(), String> {
        let c = self.runtime()?.contracts.clone();
        let n = uint64_of(&c.get_number_of_orgs()?);
        for k in 0..n {
            if let Ok(o) = c.get_org_info(&BigInt::from(k)) {
                self.core.org_info_map().upsert_org(&o.org_id, &o.parent_org_id, &o.ultimate_parent, o.level, OrgStatus(int64_of(&o.status) as u8));
            }
        }
        Ok(())
    }

    /// `populateAccountToCache`: gets an account record from the contract.
    fn populate_account_to_cache(&self, acct: &Address) -> Result<AccountInfo, String> {
        let c = self.runtime()?.contracts.clone();
        let a = c.get_account_details(acct)?;
        if int64_of(&a.status) == 0 {
            return Err(ERR_ACCOUNT_NOT_THERE.to_string());
        }
        Ok(AccountInfo { acct_id: a.account, org_id: a.org_id, role_id: a.role_id, status: AcctStatus(int64_of(&a.status) as u8), is_org_admin: a.org_admin })
    }

    /// `populateOrgToCache`: gets an org record (with its sub org list) from the contract.
    fn populate_org_to_cache(&self, org_id: &str) -> Result<OrgInfo, String> {
        let c = self.runtime()?.contracts.clone();
        let o = c.get_org_details(org_id)?;
        if int64_of(&o.status) == 0 {
            return Err(ERR_ORG_DOES_NOT_EXISTS.to_string());
        }
        let mut info = OrgInfo {
            org_id: o.org_id,
            full_org_id: String::new(),
            parent_org_id: o.parent_org_id,
            ultimate_parent: o.ultimate_parent,
            level: o.level,
            sub_org_list: None,
            status: OrgStatus(int64_of(&o.status) as u8),
        };
        // now need to build the list of sub orgs for this org
        let sub = c.get_sub_org_indexes(org_id)?;
        if sub.is_empty() {
            return Ok(info);
        }
        // range through the sub org indexes and get the org ids to populate the suborg list
        for s in sub {
            let so = c.get_org_info(&s)?;
            info.sub_org_list.get_or_insert_with(Vec::new).push(format!("{org_id}.{}", so.org_id));
        }
        Ok(info)
    }

    /// `populateRoleToCache`: gets a role record from the contract.
    fn populate_role_to_cache(&self, org_id: &str, role_id: &str) -> Result<RoleInfo, String> {
        let c = self.runtime()?.contracts.clone();
        let r = c.get_role_details(role_id, org_id)?;
        if r.org_id.is_empty() {
            return Err(ERR_INVALID_ROLE.to_string());
        }
        Ok(RoleInfo { org_id: r.org_id, role_id: r.role_id, is_voter: r.voter, is_admin: r.admin, access: AccessType(int64_of(&r.access_type) as u8), active: r.active })
    }

    /// `populateNodeCache`: gets a node record from the contract.
    fn populate_node_cache(&self, url: &str) -> Result<NodeInfo, String> {
        let c = self.runtime()?.contracts.clone();
        let d = c.get_node_details(url)?;
        if int64_of(&d.status) == 0 {
            return Err(ERR_NODE_DOES_NOT_EXISTS.to_string());
        }
        Ok(NodeInfo { org_id: d.org_id, url: d.url, status: NodeStatus(int64_of(&d.status) as u8) })
    }

    /// `populateNodeCacheAndValidate`: Go's version has two nil dereferences: it calls `GetOrg` and
    /// reads the org when that returned an error (inverted check), and it parses the hex node id
    /// (64 characters, no `enode://`) with `ParseV4`, which fails. Every path that reaches the
    /// match panics, so the only value the function can return is `false`, which is what is
    /// returned here once the nodes of the contract were read.
    fn populate_node_cache_and_validate(&self, _hex_node_id: &str, _ultimate_parent_id: &str) -> bool {
        false
    }

    // ----- the decisions -----

    /// `IsTransactionAllowed` of the service (`PermissionTransactionAllowedFunc`).
    pub fn is_transaction_allowed(&self, sender: &Address, target: &Address, value: &U256, gas_price: &U256, gas_limit: &U256, payload: &[u8], tt: TransactionType) -> Result<(), String> {
        // If permissions model is not in use return nil
        if self.core.permission_model() == PermissionModelType::Default {
            return Ok(());
        }
        match self.version {
            // `Control.TransactionAllowed` of v1: decided from the cache
            Version::V1 => match self.core.get_acct_access(sender) {
                AccessType::READ_ONLY => Err(ERR_NO_PERMISSION_FOR_TXN.to_string()),
                AccessType::TRANSACT => {
                    if tt == TransactionType::CONTRACT_DEPLOY {
                        return Err(ERR_NO_PERMISSION_FOR_TXN.to_string());
                    }
                    Ok(())
                }
                AccessType::FULL_ACCESS | AccessType::CONTRACT_DEPLOY => Ok(()),
                _ => Err(ERR_NO_PERMISSION_FOR_TXN.to_string()),
            },
            // v2: the contract decides (an `eth_call` of `transactionAllowed` at `Pending`)
            Version::V2 => {
                let rt = self.runtime()?;
                if rt.contracts.transaction_allowed(sender, target, value, gas_price, gas_limit, payload)? {
                    Ok(())
                } else {
                    Err(ERR_NO_PERMISSION_FOR_TXN.to_string())
                }
            }
        }
    }

    /// `ConnectionAllowed`: whether the node may connect to the network.
    pub fn connection_allowed(&self, enode_id: &str, ip: &str, port: u16, raft_port: u16) -> Result<bool, String> {
        match self.version {
            Version::V1 => {
                // `Control.ConnectionAllowed` of v1: an id that does not parse is "not allowed"
                let passed = match parse_v4(enode_id) {
                    Ok(n) => n,
                    Err(_) => return Ok(false),
                };
                for n in self.core.node_info_map().get_node_list() {
                    if let Ok(rec) = parse_v4(&n.url) {
                        if rec.id() == passed.id() && n.status == NodeStatus::APPROVED {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
            Version::V2 => {
                let rt = self.runtime()?;
                let is_raft = self.is_raft();
                // `GetControlService(p.getContractBackend())`: `UseDns` is `isRaft` there
                let url = get_node_url(enode_id, ip, port, raft_port, is_raft);
                let (enode, ip, port, _) = crate::contracts::get_node_details_opt(&url, is_raft, is_raft)?;
                rt.contracts.connection_allowed(&enode, &ip, port)
            }
        }
    }

    /// `IsNodePermissioned` of `permission/connection.go` as the callback of the p2p server
    /// (`SetIsNodePermissioned`): `(node, nodename, currentNode, datadir, direction)`.
    pub fn node_permissioned_fn(self: &Arc<Self>) -> IsNodePermissionedFn {
        let me = Arc::downgrade(self);
        let core = self.core.clone();
        Arc::new(move |node: &Node, nodename: &str, current_node: &str, datadir: &str, direction: &str| {
            is_node_permissioned(&core, me.upgrade().filter(|c| c.registered.load(Ordering::SeqCst)).as_deref(), node, nodename, current_node, datadir, direction)
        })
    }

    // ----- the transaction options of the API -----

    /// `getTxParams`: the options of a transaction of the API caller (`bind.NewWalletTransactor`).
    pub(crate) fn get_tx_params(&self, txa: &SendTxArgs) -> Result<TransactOpts, String> {
        let rt = self.runtime()?;
        let acct = Account { address: txa.from, url: Default::default() };
        let w = rt.accounts.find(&acct).map_err(|_| ERR_INVALID_ACCOUNT.to_string())?;
        let mut opts = new_wallet_transactor(w, acct.clone(), self.chain_id);
        opts.gas_price = Some(U256::ZERO);
        if let Some(gp) = &txa.gas_price {
            opts.gas_price = Some(gp.to_u256().ok_or_else(|| "gas price too large".to_string())?);
        }
        opts.gas_limit = DEFAULT_GAS_LIMIT;
        if let Some(g) = &txa.gas {
            opts.gas_limit = g.0;
        }
        opts.from = acct.address;
        Ok(opts)
    }
}

/// `IsNodePermissioned` (`permission/connection.go`)
pub fn is_node_permissioned(core: &PermissionCore, ctrl: Option<&PermissionCtrl>, node: &Node, nodename: &str, current_node: &str, datadir: &str, direction: &str) -> bool {
    let file_based = || quorum_p2p::permission::FileBasedPermissioning::default().is_node_permissioned(nodename, current_node, datadir, direction);
    // if we have not reached QIP714 block return full access
    if !core.permissions_enabled() {
        return file_based();
    }
    match core.permission_model() {
        PermissionModelType::Default => file_based(),
        PermissionModelType::V1 => is_node_permissioned_v1(core, &node.enode_id(), nodename, current_node, direction),
        PermissionModelType::V2 => {
            // `permissionService == nil`
            let ctrl = match ctrl {
                Some(c) => c,
                None => {
                    log::debug!("isNodePermissionedV2 connection not allowed - permissionService is not set");
                    return false;
                }
            };
            let ip = node_ip_string(node);
            match ctrl.connection_allowed(&node.enode_id(), &ip, node.tcp(), node.raft_port()) {
                Ok(allowed) => allowed,
                Err(e) => {
                    log::error!("isNodePermissionedV2 connection not allowed err={e}");
                    false
                }
            }
        }
    }
}

/// `isNodePermissionedV1`
pub fn is_node_permissioned_v1(core: &PermissionCore, enode_id: &str, nodename: &str, current_node: &str, direction: &str) -> bool {
    let short = |s: &str| s.get(..quorum_params::NODE_NAME_LENGTH).unwrap_or(s).to_string();
    for n in core.node_info_map().get_node_list() {
        if n.url.contains(enode_id) && n.status == NodeStatus::APPROVED {
            log::debug!("isNodePermissionedV1 connection={direction} nodename={} ALLOWED-BY={}", short(nodename), short(current_node));
            return true;
        }
    }
    log::debug!("isNodePermissionedV1 connection={direction} nodename={} DENIED-BY={}", short(nodename), short(current_node));
    false
}
