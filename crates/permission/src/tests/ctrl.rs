//! `permission/permission_test.go`: the service and the API on a real chain with the contracts
//! deployed from the Go bytecode. Go runs the suite with the V1 model only (`TestMain`); the tests
//! that make sense for both models run for both here.

use std::sync::Arc;

use num_bigint::BigInt;
use quorum_accounts::abi::bind::ContractBackend;
use quorum_common::{Address, U256};
use quorum_ethapi::args::SendTxArgs;

use super::sim::*;
use crate::api::QuorumControlsApi;
use crate::config::*;
use crate::contracts::{deploy_model, guardian_opts, Deployed, Version};
use crate::core::*;
use crate::ctrl::PermissionCtrl;

pub const NW_ADMIN_ORG: &str = "NETWORK_ADMIN";
pub const NW_ADMIN_ROLE: &str = "NETWORK_ADMIN_ROLE";
pub const ORG_ADMIN_ROLE: &str = "ORG_ADMIN_ROLE";
pub const NODE1: &str = "enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@127.0.0.1:21000?discport=0&raftport=50401";
pub const NODE2: &str = "enode://0ba6b9f606a43a95edc6247cdb1c1e105145817be7bcafd6b2c0ba15d58145f0dc1a194f70ba73cd6f4cdd6864edc7687f311254c7555cc32e4d45aeb1b80416@127.0.0.1:21001?discport=0&raftport=50402";
pub const NODE3: &str = "enode://579f786d4e2830bbcc02815a27e8a9bacccc9605df4dc6f20bcc1a6eb391e7225fff7cb83e5b4ecd1f3a94d8b733803f2f66b7e871961e7b029e22c155c3a778@127.0.0.1:21002?discport=0&raftport=50403";
pub const NODE4: &str = "enode://3d9ca5956b38557aba991e31cf510d4df641dce9cc26bfeb7de082f0c07abb6ede3a58410c8f249dabeecee4ad3979929ac4c7c496ad20b8cfdd061b7401b4f5@127.0.0.1:21003?discport=0&raftport=50404";
pub const NODE4_HOST: &str = "enode://3d9ca5956b38557aba991e31cf510d4df641dce9cc26bfeb7de082f0c07abb6ede3a58410c8f249dabeecee4ad3979929ac4c7c496ad20b8cfdd061b7401b4f5@lcoalhost:21003?discport=0&raftport=50404";
pub const ORG_TO_ADD: &str = "ORG1";
pub const SUB_ORG: &str = "SUB1";
pub const NEW_ROLE1: &str = "NEW_ROLE_1";
pub const NEW_ROLE2: &str = "NEW_ROLE_2";
pub const ORG_CACHE_SIZE: usize = 4;
pub const ROLE_CACHE_SIZE: usize = 4;
pub const NODE_CACHE_SIZE: usize = 2;
pub const ACCOUNT_CACHE_SIZE: usize = 4;

/// Go `typicalPermissionCtrl` + `typicalQuorumControlsAPI`
pub struct Fx {
    pub sim: Arc<SimChain>,
    pub node: Arc<SimNode>,
    pub ctrl: Arc<PermissionCtrl>,
    pub api: QuorumControlsApi,
    pub deployed: Deployed,
    pub v2: bool,
}

impl Fx {
    pub fn core(&self) -> &Arc<PermissionCore> {
        self.ctrl.core()
    }

    pub fn guardian(&self) -> Address {
        self.sim.guardian
    }

    pub fn txa(&self) -> SendTxArgs {
        SendTxArgs { from: self.sim.guardian, ..Default::default() }
    }

    pub fn invalid_txa(&self) -> SendTxArgs {
        SendTxArgs { from: arbitrary_account(), ..Default::default() }
    }

    pub fn backend(&self) -> &Arc<SimBackend> {
        &self.sim.backend
    }
}

/// `setup()` + `typicalPermissionCtrl`: the chain, the contracts, the service not yet started
pub fn permission_ctrl(v2: bool) -> Fx {
    permission_ctrl_with(v2, |_| {})
}

pub fn permission_ctrl_with(v2: bool, tweak: impl FnOnce(&mut quorum_params::ChainConfig)) -> Fx {
    let sim = Arc::new(new_sim_chain(tweak));
    permission_ctrl_on(sim, v2, false)
}

/// `commit`: the deployed contracts are committed to the chain (the Go tests keep them pending;
/// the transaction pool and the block import read the head state). `gas_price_zero`: a Quorum
/// chain (IsQuorum) only accepts transactions with a zero gas price.
pub fn permission_ctrl_on(sim: Arc<SimChain>, v2: bool, commit: bool) -> Fx {
    let version = if v2 { Version::V2 } else { Version::V1 };
    let backend: Arc<dyn ContractBackend> = sim.backend.clone();
    let mut auth = guardian_opts(sim.guardian_key.clone(), &sim.chain_id).expect("guardian transactor");
    auth.gas_price = Some(U256::ZERO);
    let deployed = deploy_model(version, &mut auth, backend.clone(), sim.guardian).expect("deploy the permission contracts");
    if commit {
        sim.backend.commit();
    }
    let pconfig = PermissionConfig {
        permissions_model: if v2 { PERMISSION_V2 } else { PERMISSION_V1 }.to_string(),
        upgrdable_address: deployed.upgr,
        interface_address: deployed.interf,
        impl_address: deployed.impl_,
        node_mgr_address: deployed.node,
        account_mgr_address: deployed.acct,
        role_mgr_address: deployed.role,
        voter_mgr_address: deployed.voter,
        org_mgr_address: deployed.org,
        nw_admin_org: NW_ADMIN_ORG.to_string(),
        nw_admin_role: NW_ADMIN_ROLE.to_string(),
        org_admin_role: ORG_ADMIN_ROLE.to_string(),
        accounts: Some(vec![sim.guardian]),
        sub_org_depth: Some(BigInt::from(10)),
        sub_org_breadth: Some(BigInt::from(10)),
    };
    let node = SimNode::new(sim.clone());
    let core = Arc::new(PermissionCore::new());
    let ctrl = PermissionCtrl::new(node.clone(), core, pconfig, false, Some(sim.chain_id)).expect("ctrl");
    // `asyncStart` is not called by the Go tests
    ctrl.update_backend(backend, sim.backend.chain.clone(), sim.am.clone()).expect("update backend");
    ctrl.mark_started();
    let api = QuorumControlsApi::new(ctrl.clone());
    Fx { sim, node, ctrl, api, deployed, v2 }
}

/// `typicalQuorumControlsAPI`
pub fn controls_api(v2: bool) -> Fx {
    let fx = permission_ctrl(v2);
    fx.ctrl.after_start().expect("AfterStart");
    fx.ctrl.populate_init_permissions(ORG_CACHE_SIZE, ROLE_CACHE_SIZE, NODE_CACHE_SIZE, ACCOUNT_CACHE_SIZE).expect("populateInitPermissions");
    fx
}

fn both(f: impl Fn(bool)) {
    f(false);
    f(true);
}

#[test]
fn after_start() {
    both(|v2| {
        let fx = permission_ctrl(v2);
        fx.ctrl.after_start().expect("AfterStart");
        let rt = fx.ctrl.runtime_for_tests();
        assert!(rt.contracts.get_network_boot_status().unwrap());
    });
}

/// KNOWN-ISSUES.md #2: a static peer named by DNS still bootstraps the permission network;
/// the concrete address is resolved in the permission service (not by `Node::ip()`).
#[test]
fn after_start_with_static_dns_node() {
    both(|v2| {
        let fx = permission_ctrl(v2);
        let url = NODE1.replace("@127.0.0.1", "@localhost");
        let node = quorum_p2p::enode::Node::parse_static(&url).expect("static DNS node parses");
        assert_eq!(node.host(), "localhost");
        assert_eq!(node.ip(), None, "Node::ip() must not resolve the hostname");
        fx.node.static_nodes.lock().unwrap().push(node);
        fx.ctrl.after_start().expect("AfterStart with a DNS static node");
        let nodes = fx.core().node_info_map().get_node_list();
        let want = NODE1.split("&raftport").next().unwrap();
        assert!(nodes.iter().any(|n| n.url == want), "static DNS node was not added with its resolved address: {:?}", nodes.iter().map(|n| &n.url).collect::<Vec<_>>());
    });
}

#[test]
fn populate_init_permissions_after_network_is_initialized() {
    both(|v2| {
        let fx = permission_ctrl(v2);
        fx.ctrl.after_start().unwrap();
        fx.ctrl.populate_init_permissions(ORG_CACHE_SIZE, ROLE_CACHE_SIZE, NODE_CACHE_SIZE, ACCOUNT_CACHE_SIZE).unwrap();
        let core = fx.core();
        let orgs = core.org_info_map().get_org_list();
        assert_eq!(orgs.len(), 1);
        let o = &orgs[0];
        assert_eq!(o.org_id, NW_ADMIN_ORG);
        assert_eq!(o.full_org_id, NW_ADMIN_ORG);
        assert_eq!(o.ultimate_parent, NW_ADMIN_ORG);
        assert_eq!(o.parent_org_id, "");
        assert_eq!(o.status, OrgStatus::APPROVED);
        assert_eq!(o.sub_org_list.as_ref().map(|l| l.len()).unwrap_or(0), 0);
        assert_eq!(o.level, BigInt::from(1));

        let roles = core.role_info_map().get_role_list();
        assert_eq!(roles.len(), 1);
        let r = &roles[0];
        assert_eq!(r.org_id, NW_ADMIN_ORG);
        assert_eq!(r.role_id, NW_ADMIN_ROLE);
        assert!(r.active && r.is_admin && r.is_voter);
        assert_eq!(r.access, AccessType::FULL_ACCESS);

        assert_eq!(core.node_info_map().get_node_list().len(), 0);

        let accts = core.acct_info_map().get_acct_list();
        assert_eq!(accts.len(), 1);
        let a = &accts[0];
        assert_eq!(a.org_id, NW_ADMIN_ORG);
        assert_eq!(a.role_id, NW_ADMIN_ROLE);
        assert_eq!(a.status, AcctStatus::ACTIVE);
        assert!(a.is_org_admin);
        assert_eq!(a.acct_id, fx.guardian());
    });
}

#[test]
fn list_apis() {
    both(|v2| {
        let fx = controls_api(v2);
        let d = fx.api.get_org_details(NW_ADMIN_ORG.to_string()).unwrap();
        assert_eq!(d.acct_list.as_ref().unwrap()[0].acct_id, fx.guardian());
        assert_eq!(d.role_list.as_ref().unwrap()[0].role_id, NW_ADMIN_ROLE);

        let e = fx.api.get_org_details("XYZ".to_string()).unwrap_err();
        assert_eq!(e.to_string(), "Org does not exist");

        assert_eq!(fx.api.node_list().len(), 0);
        assert!(!fx.api.acct_list().is_empty());
        assert!(!fx.api.org_list().is_empty());
        assert!(!fx.api.role_list().is_empty());
    });
}

fn txt<T: std::fmt::Debug>(r: Result<T, quorum_rpc::Error>) -> String {
    match r {
        Ok(v) => format!("OK({v:?})"),
        Err(e) => e.to_string(),
    }
}

fn ok(r: Result<String, quorum_rpc::Error>) {
    match r {
        Ok(s) => assert_eq!(s, "Action completed successfully"),
        Err(e) => panic!("unexpected error: {e}"),
    }
}

fn big(n: i64) -> BigInt {
    BigInt::from(n)
}

const ERR_INVALID_ACCOUNT_ID: &str = "Invalid account id";
const ERR_PENDING_APPROVAL: &str = "Pending approvals for the organization. Approve first";

#[test]
fn org_apis() {
    both(|v2| {
        let fx = controls_api(v2);
        let (api, core) = (&fx.api, fx.core());
        let (txa, invalid) = (fx.txa(), fx.invalid_txa());
        let org_admin = arbitrary_account();

        assert_eq!(txt(api.add_org(ORG_TO_ADD.into(), NODE1.into(), org_admin, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.add_org(ORG_TO_ADD.into(), NODE1.into(), org_admin, txa.clone()));
        assert_eq!(txt(api.add_org(ORG_TO_ADD.into(), NODE1.into(), org_admin, txa.clone())), ERR_PENDING_APPROVAL);

        assert_eq!(txt(api.approve_org(ORG_TO_ADD.into(), NODE1.into(), org_admin, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        assert_eq!(txt(api.approve_org("XYZ".into(), NODE1.into(), org_admin, txa.clone())), "Nothing to approve");
        ok(api.approve_org(ORG_TO_ADD.into(), NODE1.into(), org_admin, txa.clone()));

        core.org_info_map().upsert_org(ORG_TO_ADD, "", ORG_TO_ADD, big(1), OrgStatus::APPROVED);
        assert_eq!(txt(api.update_org_status(ORG_TO_ADD.into(), 1, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.update_org_status(ORG_TO_ADD.into(), 1, txa.clone()));

        core.org_info_map().upsert_org(ORG_TO_ADD, "", ORG_TO_ADD, big(1), OrgStatus::SUSPENDED);
        assert_eq!(txt(api.approve_org_status(ORG_TO_ADD.into(), 1, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.approve_org_status(ORG_TO_ADD.into(), 1, txa.clone()));

        assert_eq!(txt(api.add_sub_org(NW_ADMIN_ORG.into(), SUB_ORG.into(), "".into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.add_sub_org(NW_ADMIN_ORG.into(), SUB_ORG.into(), "".into(), txa.clone()));
        core.org_info_map().upsert_org(SUB_ORG, NW_ADMIN_ORG, NW_ADMIN_ORG, big(2), OrgStatus::APPROVED);

        assert_eq!(txt(api.add_sub_org(NW_ADMIN_ORG.into(), "ABC.12345".into(), "".into(), txa.clone())), "Org id cannot contain special characters");
        assert_eq!(txt(api.add_sub_org(NW_ADMIN_ORG.into(), "".into(), "".into(), txa.clone())), "Invalid input");

        // caching tests - cache size for org is 4. add 4 sub orgs; this will result in cache eviction
        for i in 0..ORG_CACHE_SIZE {
            let id = format!("TESTSUBORG{i}");
            ok(api.add_sub_org(NW_ADMIN_ORG.into(), id.clone(), "".into(), txa.clone()));
            core.org_info_map().upsert_org(&id, NW_ADMIN_ORG, NW_ADMIN_ORG, big(2), OrgStatus::APPROVED);
        }
        assert_eq!(core.org_info_map().get_org_list().len(), ORG_CACHE_SIZE);

        let d = api.get_org_details(NW_ADMIN_ORG.into()).unwrap();
        assert_eq!(d.acct_list.as_ref().unwrap()[0].acct_id, fx.guardian());
        assert_eq!(d.role_list.as_ref().unwrap()[0].role_id, NW_ADMIN_ROLE);
    });
}

fn connection_allowed(fx: &Fx, url: &str, expected: bool) {
    let (enode, ip, port, raft_port) = get_node_details(url, false, false).unwrap();
    if fx.ctrl.is_v2_permission() {
        assert_eq!(fx.api.connection_allowed(enode, ip, port, raft_port), expected);
    } else {
        let id = quorum_p2p::enode::parse_v4(url).unwrap().enode_id();
        assert_eq!(crate::ctrl::is_node_permissioned_v1(fx.core(), url, &enode, &enode, "INCOMING"), expected, "{id}");
    }
}

#[test]
fn node_apis() {
    both(|v2| {
        let fx = controls_api(v2);
        let (api, core) = (&fx.api, fx.core());
        let (txa, invalid) = (fx.txa(), fx.invalid_txa());
        let nw = || NW_ADMIN_ORG.to_string();

        fx.ctrl.set_is_raft(true);
        assert_eq!(txt(api.add_node(nw(), NODE2.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        connection_allowed(&fx, NODE2, false);

        ok(api.add_node(nw(), NODE2.into(), txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::APPROVED);
        connection_allowed(&fx, NODE2, true);

        assert_eq!(txt(api.update_node_status(nw(), NODE2.into(), 1, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.update_node_status(nw(), NODE2.into(), 1, txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::DEACTIVATED);
        connection_allowed(&fx, NODE2, false);

        ok(api.update_node_status(nw(), NODE2.into(), 2, txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::APPROVED);
        connection_allowed(&fx, NODE2, true);

        ok(api.update_node_status(nw(), NODE2.into(), 3, txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::BLACKLISTED);

        assert_eq!(txt(api.update_node_status(nw(), NODE2.into(), 2, txa.clone())), "Blacklisted node. Operation not allowed");

        assert_eq!(txt(api.recover_black_listed_node(nw(), NODE2.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.recover_black_listed_node(nw(), NODE2.into(), txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::RECOVERY_INITIATED);

        assert_eq!(txt(api.approve_black_listed_node_recovery(nw(), NODE2.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.approve_black_listed_node_recovery(nw(), NODE2.into(), txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE2, NodeStatus::APPROVED);

        // caching tests - cache size for Node is 2. add 2 nodes which will result in Node
        // eviction from cache. get evicted Node details using api
        ok(api.add_node(nw(), NODE3.into(), txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE3, NodeStatus::APPROVED);

        fx.ctrl.set_is_raft(true);
        assert_eq!(txt(api.add_node(nw(), NODE4_HOST.into(), txa.clone())), "Hostname not supported in the network");

        ok(api.add_node(nw(), NODE4.into(), txa.clone()));
        core.node_info_map().upsert_node(NW_ADMIN_ORG, NODE4, NodeStatus::APPROVED);

        assert_eq!(core.node_info_map().get_node_list().len(), NODE_CACHE_SIZE);
        let info = core.node_info_map().get_node_by_url(NODE4).unwrap();
        assert_eq!(info.status, NodeStatus::APPROVED);
    });
}

fn transaction_allowed(fx: &Fx, txa: &SendTxArgs, expected: bool) {
    assert_eq!(fx.api.transaction_allowed(txa.clone()), expected);
}

#[test]
fn transaction_allowed_v2_access_types() {
    let fx = controls_api(true);
    let (api, core) = (&fx.api, fx.core());
    let acct = arbitrary_account();
    let txa = fx.txa();
    let payload = quorum_common::Bytes(b"0x43d3e767000000000000000000000000000000000000000000000000000000000000000a".to_vec());
    let value = quorum_common::hexutil::Big(BigInt::from(10));
    let g = fx.guardian();
    let transaction = SendTxArgs { from: acct, to: Some(g), value: Some(value), ..Default::default() };
    let contract_call = SendTxArgs { from: acct, to: Some(g), data: Some(payload.clone()), ..Default::default() };
    let contract_create = SendTxArgs { from: acct, to: Some(Address::default()), data: Some(payload), ..Default::default() };

    for i in 0..8u8 {
        let role = format!("{NEW_ROLE1}{i}");
        ok(api.add_new_role(NW_ADMIN_ORG.into(), role.clone(), i, false, false, txa.clone()));
        core.role_info_map().upsert_role(NW_ADMIN_ORG, &role, false, false, AccessType(i), true);
        if i == 0 {
            ok(api.add_account_to_org(acct, NW_ADMIN_ORG.into(), role.clone(), txa.clone()));
        } else {
            ok(api.change_account_role(acct, NW_ADMIN_ORG.into(), role.clone(), txa.clone()));
        }
        // (transaction, call, create)
        let want = match i {
            0 => (false, false, false),
            1 => (true, false, false),
            2 => (false, false, true),
            3 => (true, true, true),
            4 => (false, true, false),
            5 => (true, true, false),
            6 => (true, false, true),
            7 => (false, true, true),
            _ => unreachable!(),
        };
        transaction_allowed(&fx, &transaction, want.0);
        transaction_allowed(&fx, &contract_call, want.1);
        transaction_allowed(&fx, &contract_create, want.2);
    }
}

#[test]
fn role_and_accounts_apis() {
    both(|v2| {
        let fx = controls_api(v2);
        let (api, core) = (&fx.api, fx.core());
        let invalid = fx.invalid_txa();
        let mut acct = arbitrary_account();
        let txa = SendTxArgs { from: fx.guardian(), to: Some(acct), ..Default::default() };
        let nw = || NW_ADMIN_ORG.to_string();

        core.set_network_boot_up_completed();
        core.set_qip714_block_reached();

        assert_eq!(txt(api.assign_admin_role(nw(), acct, NW_ADMIN_ROLE.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);

        let _ = api.assign_admin_role(nw(), acct, NW_ADMIN_ROLE.into(), txa.clone());
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NW_ADMIN_ROLE, acct, true, AcctStatus::PENDING_APPROVAL);

        assert_eq!(txt(api.approve_admin_role(nw(), acct, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        transaction_allowed(&fx, &SendTxArgs { from: acct, to: Some(acct), ..Default::default() }, false);

        ok(api.approve_admin_role(nw(), acct, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NW_ADMIN_ROLE, acct, true, AcctStatus::ACTIVE);
        transaction_allowed(&fx, &SendTxArgs { from: acct, to: Some(acct), ..Default::default() }, true);

        assert_eq!(txt(api.add_new_role(nw(), NEW_ROLE1.into(), 3, false, false, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.add_new_role(nw(), NEW_ROLE1.into(), 3, false, false, txa.clone()));
        core.role_info_map().upsert_role(NW_ADMIN_ORG, NEW_ROLE1, false, false, AccessType::FULL_ACCESS, true);

        acct = arbitrary_account();
        assert_eq!(txt(api.add_account_to_org(acct, nw(), NEW_ROLE1.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.add_account_to_org(acct, nw(), NEW_ROLE1.into(), txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE1, acct, true, AcctStatus::ACTIVE);

        assert_eq!(txt(api.remove_role(nw(), NEW_ROLE1.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        assert_eq!(txt(api.remove_role(nw(), NEW_ROLE1.into(), txa.clone())), "Accounts linked to the role. Cannot be removed");

        ok(api.add_new_role(nw(), NEW_ROLE2.into(), 3, false, false, txa.clone()));
        core.role_info_map().upsert_role(NW_ADMIN_ORG, NEW_ROLE2, false, false, AccessType::FULL_ACCESS, true);

        assert_eq!(txt(api.change_account_role(acct, nw(), NEW_ROLE2.into(), invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.change_account_role(acct, nw(), NEW_ROLE2.into(), txa.clone()));

        assert_eq!(txt(api.remove_role(nw(), NEW_ROLE1.into(), txa.clone())), "Accounts linked to the role. Cannot be removed");

        assert_eq!(txt(api.update_account_status(nw(), acct, 1, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.update_account_status(nw(), acct, 1, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE2, acct, true, AcctStatus::SUSPENDED);
        transaction_allowed(&fx, &SendTxArgs { from: acct, to: Some(acct), ..Default::default() }, false);

        ok(api.update_account_status(nw(), acct, 2, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE2, acct, true, AcctStatus::ACTIVE);

        ok(api.update_account_status(nw(), acct, 3, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE2, acct, true, AcctStatus::BLACKLISTED);
        transaction_allowed(&fx, &SendTxArgs { from: acct, to: Some(acct), ..Default::default() }, false);

        assert_eq!(txt(api.update_account_status(nw(), acct, 2, txa.clone())), "Blacklisted account. Operation not allowed");

        assert_eq!(txt(api.recover_black_listed_account(nw(), acct, invalid.clone())), ERR_INVALID_ACCOUNT_ID);
        ok(api.recover_black_listed_account(nw(), acct, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE2, acct, true, AcctStatus::RECOVERY_INITIATED);
        ok(api.approve_black_listed_account_recovery(nw(), acct, txa.clone()));
        core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE2, acct, true, AcctStatus::ACTIVE);

        // check role cache. the cache size is set to 4: insert 4 records and then retrieve the 1st role
        for i in 0..ROLE_CACHE_SIZE {
            let role = format!("TESTROLE{i}");
            ok(api.add_new_role(nw(), role.clone(), 3, false, false, txa.clone()));
            core.role_info_map().upsert_role(NW_ADMIN_ORG, &role, false, false, AccessType::FULL_ACCESS, true);
        }
        assert_eq!(core.role_info_map().get_role_list().len(), ROLE_CACHE_SIZE);
        let r = core.role_info_map().get_role(NW_ADMIN_ORG, NEW_ROLE1).unwrap();
        assert_eq!(r.role_id, NEW_ROLE1);

        // check account cache (`common.StringToAddress` of a hex string without the prefix)
        let addrs = [
            "0fbdc686b912d7722dc86510934589e0aaf3b55a",
            "9186eb3d20cbd1f5f992a950d808c4495153abd5",
            "0638e1574728b6d862dd5d3a3e0942c3be47d996",
            "ae9bc6cd5145e67fbd1887a5145271fd182f0ee7",
        ];
        for a in addrs.iter().take(ACCOUNT_CACHE_SIZE) {
            // StringToAddress is BytesToAddress([]byte(s)): the last 20 bytes of the ASCII string
            let b = a.as_bytes();
            let mut x = [0u8; 20];
            x.copy_from_slice(&b[b.len() - 20..]);
            let addr = Address::from(x);
            ok(api.add_account_to_org(addr, nw(), NEW_ROLE1.into(), txa.clone()));
            core.acct_info_map().upsert_account(NW_ADMIN_ORG, NEW_ROLE1, addr, false, AcctStatus::ACTIVE);
        }
        assert_eq!(core.acct_info_map().get_acct_list().len(), ACCOUNT_CACHE_SIZE);
        let info = core.acct_info_map().get_account(&acct).unwrap();
        assert!(info.is_some());
    });
}

#[test]
fn when_update_file() {
    let fx = permission_ctrl(false);
    fx.ctrl.after_start().unwrap();
    fx.ctrl.populate_init_permissions(ORG_CACHE_SIZE, ROLE_CACHE_SIZE, NODE_CACHE_SIZE, ACCOUNT_CACHE_SIZE).unwrap();

    let d = std::env::temp_dir().join(format!("qdata-{:x}", rand_u64()));
    std::fs::create_dir_all(&d).unwrap();
    let node: &dyn PeerControl = &*fx.node;
    // the permissioned-nodes.json file does not exist yet: an error, nothing written
    let _ = update_permissioned_nodes(node, &d, NODE1, NodeOperation::Add, true);

    let perm = d.join("permissioned-nodes.json");
    std::fs::File::create(&perm).unwrap();
    let _ = update_file(std::path::Path::new("testFile"), NODE2, NodeOperation::Add, false);
    let _ = update_file(&perm, NODE2, NodeOperation::Add, false);
    let _ = update_file(&perm, NODE2, NodeOperation::Add, true);
    let _ = update_file(&perm, NODE2, NodeOperation::Add, true);
    let _ = update_file(&perm, NODE1, NodeOperation::Add, false);
    let _ = update_file(&perm, NODE1, NodeOperation::Delete, false);
    let _ = update_file(&perm, NODE1, NodeOperation::Delete, false);

    let list: Vec<String> = serde_json::from_slice(&std::fs::read(&perm).unwrap()).unwrap();
    assert_eq!(list.len(), 1);
    let _ = update_permissioned_nodes(node, &d, NODE1, NodeOperation::Add, true);
    let _ = update_permissioned_nodes(node, &d, NODE1, NodeOperation::Delete, true);
    let list: Vec<String> = serde_json::from_slice(&std::fs::read(&perm).unwrap()).unwrap();
    assert_eq!(list.len(), 1);

    let _ = update_disallowed_nodes(&d, NODE2, NodeOperation::Add);
    let _ = update_disallowed_nodes(&d, NODE2, NodeOperation::Delete);
    let list: Vec<String> = serde_json::from_slice(&std::fs::read(d.join("disallowed-nodes.json")).unwrap()).unwrap();
    assert_eq!(list.len(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn parse_permission_config_files() {
    let d = std::env::temp_dir().join(format!("qdata-{:x}", rand_u64()));
    std::fs::create_dir_all(&d).unwrap();
    assert!(parse_permission_config(&d).is_err(), "expected file not there error");

    let file = d.join("permission-config.json");
    std::fs::File::create(&file).unwrap();
    assert!(parse_permission_config(&d).is_err(), "expected unmarshalling error");

    let mut c = PermissionConfig {
        nw_admin_org: NW_ADMIN_ORG.into(),
        nw_admin_role: NW_ADMIN_ROLE.into(),
        org_admin_role: ORG_ADMIN_ROLE.into(),
        sub_org_breadth: Some(BigInt::from(0)),
        sub_org_depth: Some(BigInt::from(0)),
        ..Default::default()
    };
    let write = |c: &PermissionConfig| {
        let _ = std::fs::remove_file(&file);
        std::fs::write(&file, c.to_json()).unwrap();
    };
    write(&c);
    assert!(parse_permission_config(&d).is_err(), "permission model not given error");
    c.permissions_model = "ABCD".into();
    write(&c);
    assert!(parse_permission_config(&d).is_err(), "invalid permission model error");
    c.permissions_model = "v1".into();
    write(&c);
    assert!(parse_permission_config(&d).is_err(), "expected account not given error");
    let a = {
        // common.StringToAddress("0xed9d02e382b34818e88b88a309c7fe71e65f419d")
        let b = "0xed9d02e382b34818e88b88a309c7fe71e65f419d".as_bytes();
        let mut x = [0u8; 20];
        x.copy_from_slice(&b[b.len() - 20..]);
        Address::from(x)
    };
    c.accounts = Some(vec![a]);
    write(&c);
    // depth and breadth are 0 (set, so not nil): the Go test expects "sub org depth not set" for the zero values
    assert!(parse_permission_config(&d).is_err(), "expected sub org depth not set error");
    c.sub_org_breadth = Some(BigInt::from(4));
    c.sub_org_depth = Some(BigInt::from(4));
    write(&c);
    assert!(parse_permission_config(&d).is_err(), "expected contract address error");
    c.interface_address = a;
    write(&c);
    let parsed = parse_permission_config(&d).unwrap();
    assert!(!parsed.is_empty(), "expected non empty object");
    let _ = std::fs::remove_dir_all(&d);
}

/// `TestIsTransactionAllowed_V1`
#[test]
fn is_transaction_allowed_v1() {
    let fx = controls_api(false);
    let core = fx.core();
    let bytes_to_address = |b: &[u8]| {
        let mut a = [0u8; 20];
        let n = b.len().min(20);
        a[20 - n..].copy_from_slice(&b[b.len() - n..]);
        Address::from(a)
    };
    let (acct1, acct2) = (bytes_to_address(b"permission"), bytes_to_address(b"perm-test"));
    core.set_defaults(NW_ADMIN_ROLE, ORG_ADMIN_ROLE, false);
    core.set_qip714_block_reached();
    core.set_network_boot_up_completed();
    core.set_org_info_map(OrgCache::new(quorum_params::DEFAULT_ORGCACHE_SIZE));
    core.set_role_info_map(RoleCache::new(quorum_params::DEFAULT_ROLECACHE_SIZE));
    core.set_acct_info_map(AcctCache::new(quorum_params::DEFAULT_ACCOUNTCACHE_SIZE));

    core.org_info_map().upsert_org(ORG_ADMIN_ROLE, "", ORG_ADMIN_ROLE, big(1), OrgStatus::APPROVED);
    core.role_info_map().upsert_role(ORG_ADMIN_ROLE, "ROLE1", false, false, AccessType::TRANSACT, true);
    core.role_info_map().upsert_role(ORG_ADMIN_ROLE, "ROLE2", false, false, AccessType::CONTRACT_DEPLOY, true);
    core.role_info_map().upsert_role(ORG_ADMIN_ROLE, "ROLE3", false, false, AccessType::FULL_ACCESS, true);
    let acct3 = bytes_to_address(b"permission-test1");
    let acct4 = bytes_to_address(b"permission-test2");
    core.acct_info_map().upsert_account(ORG_ADMIN_ROLE, "ROLE1", acct1, false, AcctStatus::ACTIVE);
    core.acct_info_map().upsert_account(ORG_ADMIN_ROLE, "ROLE2", acct2, false, AcctStatus::ACTIVE);
    core.acct_info_map().upsert_account(ORG_ADMIN_ROLE, "ROLE3", acct3, false, AcctStatus::ACTIVE);

    let cases = [
        ("transact: value transfer", acct1, TransactionType::VALUE_TRANSFER, false),
        ("transact: contract call", acct1, TransactionType::CONTRACT_CALL, false),
        ("transact: contract deploy", acct1, TransactionType::CONTRACT_DEPLOY, true),
        ("deploy: value transfer", acct2, TransactionType::VALUE_TRANSFER, false),
        ("deploy: contract call", acct2, TransactionType::CONTRACT_CALL, false),
        ("deploy: contract deploy", acct2, TransactionType::CONTRACT_DEPLOY, false),
        ("full: value transfer", acct3, TransactionType::VALUE_TRANSFER, false),
        ("full: contract call", acct3, TransactionType::CONTRACT_CALL, false),
        ("full: contract deploy", acct3, TransactionType::CONTRACT_DEPLOY, false),
        ("un-permissioned: value transfer", acct4, TransactionType::VALUE_TRANSFER, true),
        ("un-permissioned: contract call", acct4, TransactionType::CONTRACT_CALL, true),
        ("un-permissioned: contract deploy", acct4, TransactionType::CONTRACT_DEPLOY, true),
    ];
    for (name, a, tt, want_err) in cases {
        let r = core.is_transaction_allowed(&a, &Address::default(), &U256::ZERO, &U256::ZERO, &U256::ZERO, &[], tt);
        assert_eq!(r.is_err(), want_err, "{name}: {r:?}");
    }
}
