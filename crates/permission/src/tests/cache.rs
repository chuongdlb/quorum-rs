//! `permission/core/cache_test.go`

use num_bigint::BigInt;
use quorum_common::{Address, U256};
use quorum_p2p::enode::{parse_v4, ID};

use crate::core::*;

const NETWORKADMIN: &str = "NWADMIN";
const ORGADMIN: &str = "OADMIN";
const NODE1: &str = "enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@127.0.0.1:21000?discport=0&raftport=50401";
const NODE2: &str = "enode://0ba6b9f606a43a95edc6247cdb1c1e105145817be7bcafd6b2c0ba15d58145f0dc1a194f70ba73cd6f4cdd6864edc7687f311254c7555cc32e4d45aeb1b80416@127.0.0.1:21001?discport=0&raftport=50402";

fn bytes_to_address(b: &[u8]) -> Address {
    let mut a = [0u8; 20];
    let n = b.len().min(20);
    a[20 - n..].copy_from_slice(&b[b.len() - n..]);
    Address::from(a)
}

fn acct1() -> Address {
    bytes_to_address(b"permission")
}
fn acct2() -> Address {
    bytes_to_address(b"perm-test")
}

fn big(n: i64) -> BigInt {
    BigInt::from(n)
}

#[test]
fn set_sync_status() {
    let core = PermissionCore::new();
    assert!(!core.get_sync_status());
    core.set_sync_status();
    assert!(core.get_sync_status());
}

#[test]
fn set_defaults() {
    let core = PermissionCore::new();
    core.set_defaults(NETWORKADMIN, ORGADMIN, false);
    let (nw, org, access) = core.get_defaults();
    assert_eq!(nw, NETWORKADMIN);
    assert_eq!(org, ORGADMIN);
    assert_eq!(access, AccessType::FULL_ACCESS);

    core.set_network_boot_up_completed();
    core.set_qip714_block_reached();
    let (_, _, access) = core.get_defaults();
    assert_eq!(access, AccessType::READ_ONLY);
}

#[test]
fn org_cache_upsert_org() {
    let core = PermissionCore::new();
    core.set_org_info_map(OrgCache::new(quorum_params::DEFAULT_ORGCACHE_SIZE));
    let orgs = core.org_info_map();

    orgs.upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    let info = orgs.get_org(NETWORKADMIN).unwrap();
    assert_eq!(info.org_id, NETWORKADMIN);

    orgs.upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::SUSPENDED);
    assert_eq!(orgs.get_org(NETWORKADMIN).unwrap().status, OrgStatus::SUSPENDED);

    orgs.upsert_org(ORGADMIN, "", ORGADMIN, big(1), OrgStatus::APPROVED);
    assert_eq!(orgs.get_org_list().len(), 2);

    orgs.upsert_org("SUB1", ORGADMIN, ORGADMIN, big(2), OrgStatus::APPROVED);
    assert_eq!(orgs.get_org_list().len(), 3);

    orgs.upsert_org("SUB1", ORGADMIN, ORGADMIN, big(2), OrgStatus::SUSPENDED);
    assert_eq!(orgs.get_org_list().len(), 3);
}

#[test]
fn node_cache_upsert_node() {
    let nodes = NodeCache::new(quorum_params::DEFAULT_NODECACHE_SIZE);
    nodes.upsert_node(NETWORKADMIN, NODE1, NodeStatus::APPROVED);
    let n = nodes.get_node_by_url(NODE1).unwrap();
    assert_eq!(n.org_id, NETWORKADMIN);
    assert_eq!(n.url, NODE1);

    nodes.upsert_node(ORGADMIN, NODE2, NodeStatus::APPROVED);
    assert_eq!(nodes.get_node_list().len(), 2);

    nodes.upsert_node(ORGADMIN, NODE2, NodeStatus::DEACTIVATED);
    assert_eq!(nodes.get_node_by_url(NODE2).unwrap().status, NodeStatus::DEACTIVATED);
}

#[test]
fn role_cache_upsert_role() {
    let roles = RoleCache::new(quorum_params::DEFAULT_ROLECACHE_SIZE);
    roles.upsert_role(NETWORKADMIN, NETWORKADMIN, true, true, AccessType::FULL_ACCESS, true);
    let r = roles.get_role(NETWORKADMIN, NETWORKADMIN).unwrap();
    assert_eq!(r.org_id, NETWORKADMIN);
    assert_eq!(r.role_id, NETWORKADMIN);

    roles.upsert_role(ORGADMIN, ORGADMIN, true, true, AccessType::FULL_ACCESS, true);
    assert_eq!(roles.get_role_list().len(), 2);

    roles.upsert_role(ORGADMIN, ORGADMIN, true, true, AccessType::FULL_ACCESS, false);
    assert!(!roles.get_role(ORGADMIN, ORGADMIN).unwrap().active);
}

#[test]
fn acct_cache_upsert_account() {
    let core = PermissionCore::new();
    // GetAcctListRole needs the org cache
    core.set_org_info_map(OrgCache::new(quorum_params::DEFAULT_ORGCACHE_SIZE));
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.org_info_map().upsert_org(ORGADMIN, "", ORGADMIN, big(1), OrgStatus::APPROVED);
    let accts = AcctCache::new(quorum_params::DEFAULT_ACCOUNTCACHE_SIZE);
    core.set_acct_info_map(accts);
    let accts = core.acct_info_map();

    accts.upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    let a = accts.get_account(&acct1()).unwrap().unwrap();
    assert_eq!(a.org_id, NETWORKADMIN);
    assert_eq!(a.acct_id, acct1());

    accts.upsert_account(ORGADMIN, ORGADMIN, acct2(), true, AcctStatus::ACTIVE);
    assert_eq!(accts.get_acct_list().len(), 2);

    accts.upsert_account(ORGADMIN, ORGADMIN, acct2(), true, AcctStatus::BLACKLISTED);
    assert_eq!(accts.get_account(&acct2()).unwrap().unwrap().status, AcctStatus::BLACKLISTED);

    assert_eq!(accts.get_acct_list_org(NETWORKADMIN).len(), 1);
    assert_eq!(core.get_acct_list_role(NETWORKADMIN, NETWORKADMIN).len(), 1);
}

#[test]
fn get_acct_access() {
    let core = PermissionCore::new();
    // default access when the cache is not populated, should return default access
    core.set_defaults(NETWORKADMIN, ORGADMIN, false);
    core.set_qip714_block_reached();
    core.set_network_boot_up_completed();
    assert_eq!(core.get_acct_access(&acct1()), AccessType::READ_ONLY);

    // Create an org with two roles and two accounts linked to different roles
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.role_info_map().upsert_role(NETWORKADMIN, NETWORKADMIN, true, true, AccessType::FULL_ACCESS, true);
    core.role_info_map().upsert_role(NETWORKADMIN, "ROLE1", true, true, AccessType::FULL_ACCESS, true);
    core.acct_info_map().upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    core.acct_info_map().upsert_account(NETWORKADMIN, "ROLE1", acct2(), true, AcctStatus::ACTIVE);
    assert_eq!(core.get_acct_access(&acct1()), AccessType::FULL_ACCESS);

    // mark the org as pending suspension. The account access should not change
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::PENDING_SUSPENSION);
    assert_eq!(core.get_acct_access(&acct1()), AccessType::FULL_ACCESS);

    // suspend the org and the account access should be readonly now
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::SUSPENDED);
    assert_eq!(core.get_acct_access(&acct1()), AccessType::READ_ONLY);

    // mark the role as inactive and account access should now be read only
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.role_info_map().upsert_role(NETWORKADMIN, "ROLE1", true, true, AccessType::FULL_ACCESS, false);
    assert_eq!(core.get_acct_access(&acct2()), AccessType::READ_ONLY);
}

#[test]
fn validate_node_for_txn() {
    let core = PermissionCore::new();
    // pass the enode as null and the response should be true
    assert!(core.validate_node_for_txn(&ID([0u8; 32]), &acct1()));

    core.set_qip714_block_reached();
    core.set_network_boot_up_completed();
    // (the Go test relies on the caches the earlier tests of the package filled: the account of the
    // network admin org and the nodes of `TestNodeCache_UpsertNode`)
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.org_info_map().upsert_org(ORGADMIN, "", ORGADMIN, big(1), OrgStatus::APPROVED);
    core.acct_info_map().upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    core.node_info_map().upsert_node(NETWORKADMIN, NODE1, NodeStatus::APPROVED);
    core.node_info_map().upsert_node(ORGADMIN, NODE2, NodeStatus::DEACTIVATED);
    // if a proper enode id is not passed, return should be false
    let mut junk = [0u8; 32];
    junk[..5].copy_from_slice(&[0x41, 0x43, 0x43, 0x44, 0x45]);
    assert!(!core.validate_node_for_txn(&ID(junk), &acct1()));

    // if cache is not populated but the enode and account details are proper, should return true
    let node1 = parse_v4(NODE1).unwrap();
    assert!(core.validate_node_for_txn(&node1.id(), &acct1()));

    // populate an org, account and node. validate access
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.node_info_map().upsert_node(NETWORKADMIN, NODE1, NodeStatus::APPROVED);
    core.acct_info_map().upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    assert!(core.validate_node_for_txn(&node1.id(), &acct1()));

    // test access from a node not linked to the org. should return false
    core.org_info_map().upsert_org(ORGADMIN, "", ORGADMIN, big(1), OrgStatus::APPROVED);
    core.node_info_map().upsert_node(ORGADMIN, NODE2, NodeStatus::APPROVED);
    core.acct_info_map().upsert_account(ORGADMIN, ORGADMIN, acct2(), true, AcctStatus::ACTIVE);
    assert!(!core.validate_node_for_txn(&node1.id(), &acct2()));
}

/// `enode.ParseV4()` honors a single hex node id even though it does not follow the enode URI scheme.
#[test]
fn validate_node_for_txn_when_using_only_hex_node_id() {
    let core = PermissionCore::new();
    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.node_info_map().upsert_node(NETWORKADMIN, NODE1, NodeStatus::APPROVED);
    core.acct_info_map().upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    let key = quorum_crypto::generate_key();
    let pubkey = quorum_crypto::from_ecdsa_pub(&key.public_key());
    let hex: String = pubkey[1..].iter().map(|b| format!("{b:02x}")).collect();
    let node = parse_v4(&hex).unwrap();

    core.set_qip714_block_reached();
    core.set_network_boot_up_completed();
    assert!(!core.validate_node_for_txn(&node.id(), &acct1()));
}

/// test the cache limit
#[test]
fn lru_cache_limit() {
    let core = PermissionCore::new();
    for i in 0..quorum_params::DEFAULT_ORGCACHE_SIZE {
        core.org_info_map().upsert_org(&format!("ORG{i}"), "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    }
    assert!(core.org_info_map().get_org("ORG1").is_ok());
}

#[test]
fn check_if_admin_account() {
    let core = PermissionCore::new();
    core.set_defaults(NETWORKADMIN, ORGADMIN, false);
    core.set_qip714_block_reached();
    // (the Go test relies on the boot up flag set by an earlier test of the package)
    core.set_network_boot_up_completed();

    let acct = |s: &str| bytes_to_address(s.as_bytes());
    let (a3, a4, a5, a6, a7, a8, a9) = (
        acct("permission-test1"),
        acct("permission-test2"),
        acct("permission-test3"),
        acct("permission-test4"),
        acct("permission-test5"),
        acct("permission-test6"),
        acct("unassigned-account"),
    );

    core.org_info_map().upsert_org(NETWORKADMIN, "", NETWORKADMIN, big(1), OrgStatus::APPROVED);
    core.org_info_map().upsert_org(ORGADMIN, "", ORGADMIN, big(1), OrgStatus::APPROVED);

    let r = core.role_info_map();
    r.upsert_role(NETWORKADMIN, NETWORKADMIN, true, true, AccessType::FULL_ACCESS, true);
    r.upsert_role(NETWORKADMIN, "ROLE1", true, false, AccessType::TRANSACT, true);
    r.upsert_role(NETWORKADMIN, "ROLE2", true, true, AccessType::TRANSACT, false);
    r.upsert_role(ORGADMIN, ORGADMIN, true, true, AccessType::FULL_ACCESS, true);
    r.upsert_role(ORGADMIN, "ROLE1", true, false, AccessType::TRANSACT, true);
    r.upsert_role(ORGADMIN, "ROLE2", true, true, AccessType::TRANSACT, false);

    let a = core.acct_info_map();
    a.upsert_account(NETWORKADMIN, NETWORKADMIN, acct1(), true, AcctStatus::ACTIVE);
    a.upsert_account(NETWORKADMIN, "ROLE1", acct2(), false, AcctStatus::ACTIVE);
    a.upsert_account(NETWORKADMIN, "ROLE2", a3, true, AcctStatus::ACTIVE);
    a.upsert_account(NETWORKADMIN, NETWORKADMIN, a4, true, AcctStatus::BLACKLISTED);
    a.upsert_account(ORGADMIN, ORGADMIN, a5, true, AcctStatus::ACTIVE);
    a.upsert_account(ORGADMIN, "ROLE1", a6, false, AcctStatus::ACTIVE);
    a.upsert_account(ORGADMIN, "ROLE2", a7, true, AcctStatus::ACTIVE);
    a.upsert_account(ORGADMIN, ORGADMIN, a8, true, AcctStatus::BLACKLISTED);

    let cases = [
        ("Network admin account", acct1(), true),
        ("Normal account in Network admin org", acct2(), false),
        ("Account linked to an inactive org admin role - network admin org", acct2(), false),
        ("Network admin account which is blacklisted", a4, false),
        ("Org admin account", a5, true),
        ("Normal account in in org", a6, false),
        ("Account linked to an inactive org admin role in org", a7, false),
        ("org admin account which is blacklisted", a8, false),
        ("Unassigned account", a9, false),
    ];
    for (name, acct, want) in cases {
        assert_eq!(core.check_if_admin_account(&acct), want, "{name}");
    }
}

#[test]
fn check_if_org_active() {
    let core = PermissionCore::new();
    core.set_org_info_map(OrgCache::new(quorum_params::DEFAULT_ORGCACHE_SIZE));
    let o = core.org_info_map();
    o.upsert_org("ORG1", "", "ORG1", big(1), OrgStatus::APPROVED);
    o.upsert_org("ORG2", "", "ORG2", big(1), OrgStatus::PENDING_SUSPENSION);
    o.upsert_org("ORG3", "ORG1", "ORG1", big(2), OrgStatus::APPROVED);
    o.upsert_org("ORG4", "ORG2", "ORG2", big(2), OrgStatus::APPROVED);
    o.upsert_org("ORG5", "", "ORG5", big(1), OrgStatus::SUSPENDED);
    o.upsert_org("ORG6", "ORG5", "ORG5", big(2), OrgStatus::APPROVED);
    o.upsert_org("ORG7", "ORG5", "ORG5", big(2), OrgStatus::SUSPENDED);

    let cases = [
        ("Org is approved", "ORG1", true),
        ("Org under suspension", "ORG2", true),
        ("Sub org approved", "ORG1.ORG3", true),
        ("Sub org approved under a pending suspension org", "ORG2.ORG4", true),
        ("Org suspended", "ORG5", false),
        ("Approved sub org under a suspended org", "ORG5.ORG6", false),
        ("Suspended sub org under a suspended org", "ORG5.ORG7", false),
    ];
    for (name, org, want) in cases {
        assert_eq!(core.check_if_org_active(org), want, "{name}");
    }
    let _ = U256::ZERO;
}
