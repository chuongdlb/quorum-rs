//! `permission/v1/backend.go` and `permission/v2/backend.go`: the watchers of the contract events
//! that keep the caches (and permissioned-nodes.json / disallowed-nodes.json) up to date
//! (`ManageOrgPermissions`, `ManageNodePermissions`, `ManageRolePermissions`,
//! `ManageAccountPermissions`, `MonitorNetworkBootUp`).
//!
//! Go subscribes each event of a contract on a channel of its own and `select`s over them, which
//! picks a ready channel at random. Here one subscription per contract carries all of its events
//! and the events are handled in the order of the chain (a refinement: Go may reorder events that
//! arrive together).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use num_bigint::BigInt;
use quorum_accounts::abi::bind::BoundContract;
use quorum_accounts::abi::Value;
use quorum_accounts::ethereum::FilterQuery;
use quorum_common::{Address, Hash, U256};
use quorum_rpc::Context;
use quorum_types::Log;

use crate::config::*;
use crate::contracts::{map_addr, map_big, map_bool, map_string, parsed_abi, uint64_of, Kind, Version};
use crate::core::*;
use crate::ctrl::PermissionCtrl;

/// A handler of the decoded events of a contract: `(event name, fields)`.
type Handler = Box<dyn Fn(&str, &BTreeMap<String, Value>) + Send + 'static>;

/// `WatchOpts{Start: 1}` subscriptions of all `events` of one contract, with a thread that decodes
/// the logs and hands them to `handler` until the service stops.
fn watch(ctrl: &Arc<PermissionCtrl>, version: Version, kind: Kind, address: Address, events: &[&str], what: &str, handler: Handler) -> Result<(), String> {
    let rt = ctrl.runtime()?;
    let abi = parsed_abi(version, kind);
    let mut ids: Vec<Hash> = vec![];
    let mut by_id: Vec<(Hash, String)> = vec![];
    for e in events {
        let id = abi.events.get(*e).map(|ev| ev.id).ok_or_else(|| format!("failed {what}: unknown event {e}"))?;
        ids.push(id);
        by_id.push((id, e.to_string()));
    }
    let query = FilterQuery { addresses: vec![address], topics: vec![ids], from_block: Some(U256::from(1u64)), ..Default::default() };
    let (tx, rx) = sync_channel::<Log>(128);
    let sub = rt.backend.subscribe_filter_logs(&Context::background(), &query, tx).map_err(|e| format!("failed {what}: {e}"))?;
    let bound = BoundContract::new(address, abi.clone(), None, None, None);
    let stop = ctrl.stop.clone();
    let quit_msg = what.to_string();
    std::thread::spawn(move || loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(log) => {
                let name = match log.topics.first().and_then(|t| by_id.iter().find(|(id, _)| id == t)) {
                    Some((_, n)) => n.clone(),
                    None => continue,
                };
                let mut m = BTreeMap::new();
                if let Err(e) = bound.unpack_log_into_map(&mut m, &name, &log) {
                    log::error!("permission: cannot decode {name} event: {e}");
                    continue;
                }
                handler(&name, &m);
            }
            Err(RecvTimeoutError::Timeout) => {
                if stop.is_stopped() {
                    sub.unsubscribe();
                    log::info!("quit {quit_msg} watch");
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    });
    Ok(())
}

fn status_u8(m: &BTreeMap<String, Value>, k: &str) -> Result<u8, String> {
    Ok(uint64_of(&map_big(m, k)?) as u8)
}

/// `ManageAccountPermissions`
pub fn manage_account_permissions(ctrl: &Arc<PermissionCtrl>) -> Result<(), String> {
    let rt = ctrl.runtime()?;
    let core = ctrl.core.clone();
    let handler: Handler = Box::new(move |name, m| {
        let r: Result<(), String> = (|| {
            match name {
                "AccountAccessModified" => core.acct_info_map().upsert_account(
                    &map_string(m, "_orgId")?,
                    &map_string(m, "_roleId")?,
                    map_addr(m, "_account")?,
                    map_bool(m, "_orgAdmin")?,
                    AcctStatus(status_u8(m, "_status")?),
                ),
                // the status of a revoked access is set to active (as Go does)
                "AccountAccessRevoked" => core.acct_info_map().upsert_account(
                    &map_string(m, "_orgId")?,
                    &map_string(m, "_roleId")?,
                    map_addr(m, "_account")?,
                    map_bool(m, "_orgAdmin")?,
                    AcctStatus::ACTIVE,
                ),
                "AccountStatusChanged" => {
                    let account = map_addr(m, "_account")?;
                    match core.acct_info_map().get_account(&account) {
                        Ok(Some(ac)) => core.acct_info_map().upsert_account(&map_string(m, "_orgId")?, &ac.role_id, account, ac.is_org_admin, AcctStatus(status_u8(m, "_status")?)),
                        Ok(None) => log::info!("error fetching account information err=<nil>"),
                        Err(e) => log::info!("error fetching account information err={e}"),
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            log::error!("permission: {name}: {e}");
        }
    });
    watch(
        ctrl,
        ctrl.version,
        Kind::AcctManager,
        rt.contracts.config.account_mgr_address,
        &["AccountAccessModified", "AccountAccessRevoked", "AccountStatusChanged"],
        "account contract",
        handler,
    )
    .map_err(|e| e.replace("account contract", "AccountAccessModified"))
}

/// `ManageRolePermissions`
pub fn manage_role_permissions(ctrl: &Arc<PermissionCtrl>) -> Result<(), String> {
    let rt = ctrl.runtime()?;
    let core = ctrl.core.clone();
    let handler: Handler = Box::new(move |name, m| {
        let r: Result<(), String> = (|| {
            match name {
                "RoleCreated" => core.role_info_map().upsert_role(
                    &map_string(m, "_orgId")?,
                    &map_string(m, "_roleId")?,
                    map_bool(m, "_isVoter")?,
                    map_bool(m, "_isAdmin")?,
                    AccessType(status_u8(m, "_baseAccess")?),
                    true,
                ),
                "RoleRevoked" => {
                    let (org, role) = (map_string(m, "_orgId")?, map_string(m, "_roleId")?);
                    match core.role_info_map().get_role(&org, &role) {
                        Ok(r) => core.role_info_map().upsert_role(&org, &role, r.is_voter, r.is_admin, r.access, false),
                        Err(_) => log::error!("Revoke role - cache is missing role org={org} role={role}"),
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            log::error!("permission: {name}: {e}");
        }
    });
    watch(ctrl, ctrl.version, Kind::RoleManager, rt.contracts.config.role_mgr_address, &["RoleCreated", "RoleRevoked"], "role contract", handler)
}

/// `ManageOrgPermissions`
pub fn manage_org_permissions(ctrl: &Arc<PermissionCtrl>) -> Result<(), String> {
    let rt = ctrl.runtime()?;
    let core = ctrl.core.clone();
    let handler: Handler = Box::new(move |name, m| {
        let r: Result<(), String> = (|| {
            let fields = |m: &BTreeMap<String, Value>| -> Result<(String, String, String, BigInt), String> {
                Ok((map_string(m, "_orgId")?, map_string(m, "_porgId")?, map_string(m, "_ultParent")?, map_big(m, "_level")?))
            };
            let (org, porg, ult, level) = fields(m)?;
            let orgs = core.org_info_map();
            match name {
                "OrgPendingApproval" => orgs.upsert_org(&org, &porg, &ult, level, OrgStatus(status_u8(m, "_status")?)),
                "OrgApproved" => orgs.upsert_org(&org, &porg, &ult, level, OrgStatus::APPROVED),
                "OrgSuspended" => orgs.upsert_org(&org, &porg, &ult, level, OrgStatus::SUSPENDED),
                "OrgSuspensionRevoked" => orgs.upsert_org(&org, &porg, &ult, level, OrgStatus::APPROVED),
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            log::error!("permission: {name}: {e}");
        }
    });
    watch(
        ctrl,
        ctrl.version,
        Kind::OrgManager,
        rt.contracts.config.org_mgr_address,
        &["OrgPendingApproval", "OrgApproved", "OrgSuspended", "OrgSuspensionRevoked"],
        "org contract",
        handler,
    )
}

const NODE_EVENTS: [&str; 7] = ["NodeApproved", "NodeProposed", "NodeDeactivated", "NodeActivated", "NodeBlacklisted", "NodeRecoveryInitiated", "NodeRecoveryCompleted"];

/// `ManageNodePermissions`
pub fn manage_node_permissions(ctrl: &Arc<PermissionCtrl>) -> Result<(), String> {
    let rt = ctrl.runtime()?;
    let version = ctrl.version;
    let me = Arc::downgrade(ctrl);
    let core = ctrl.core.clone();
    let data_dir: PathBuf = ctrl.node.data_dir();
    let handler: Handler = Box::new(move |name, m| {
        let ctrl = match me.upgrade() {
            Some(c) => c,
            None => return,
        };
        let r: Result<(), String> = (|| {
            let is_raft = ctrl.is_raft();
            let org_id = map_string(m, "_orgId")?;
            // V1 events carry the URL, V2 events the parts of it
            let url = match version {
                Version::V1 => map_string(m, "_enodeId")?,
                Version::V2 => get_node_url(&map_string(m, "_enodeId")?, &map_string(m, "_ip")?, uint64_of(&map_big(m, "_port")?) as u16, uint64_of(&map_big(m, "_raftport")?) as u16, is_raft),
            };
            let nodes = core.node_info_map();
            let peers: &dyn PeerControl = &*ctrl.node;
            let perm_update = |op: NodeOperation| {
                if let Err(e) = update_permissioned_nodes(peers, &data_dir, &url, op, is_raft) {
                    log::error!("error updating permissioned-nodes.json err={e}");
                }
            };
            let disallowed_update = |op: NodeOperation| {
                if let Err(e) = update_disallowed_nodes(&data_dir, &url, op) {
                    log::error!("error updating disallowed-nodes.json err={e}");
                }
            };
            match name {
                "NodeApproved" => {
                    perm_update(NodeOperation::Add);
                    nodes.upsert_node(&org_id, &url, NodeStatus::APPROVED);
                }
                "NodeProposed" => nodes.upsert_node(&org_id, &url, NodeStatus::PENDING_APPROVAL),
                "NodeDeactivated" => {
                    perm_update(NodeOperation::Delete);
                    nodes.upsert_node(&org_id, &url, NodeStatus::DEACTIVATED);
                }
                "NodeActivated" => {
                    perm_update(NodeOperation::Add);
                    nodes.upsert_node(&org_id, &url, NodeStatus::APPROVED);
                }
                "NodeBlacklisted" => {
                    nodes.upsert_node(&org_id, &url, NodeStatus::BLACKLISTED);
                    disallowed_update(NodeOperation::Add);
                    perm_update(NodeOperation::Delete);
                }
                "NodeRecoveryInitiated" => nodes.upsert_node(&org_id, &url, NodeStatus::RECOVERY_INITIATED),
                "NodeRecoveryCompleted" => {
                    nodes.upsert_node(&org_id, &url, NodeStatus::APPROVED);
                    disallowed_update(NodeOperation::Delete);
                    perm_update(NodeOperation::Add);
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            log::error!("permission: {name}: {e}");
        }
    });
    watch(ctrl, version, Kind::NodeManager, rt.contracts.config.node_mgr_address, &NODE_EVENTS, "node contract", handler)
}

/// `MonitorNetworkBootUp`: V1 watches `PermissionsInitialized` of the implementation contract and
/// completes the network boot; V2 does nothing.
pub fn monitor_network_boot_up(ctrl: &Arc<PermissionCtrl>) -> Result<(), String> {
    if ctrl.version != Version::V1 {
        return Ok(());
    }
    let rt = ctrl.runtime()?;
    let core = ctrl.core.clone();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler: Handler = Box::new(move |_name, m| {
        // the Go watcher returns after the first event
        if done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Ok(true) = map_bool(m, "_networkBootStatus") {
            core.set_network_boot_up_completed();
        }
    });
    watch(ctrl, ctrl.version, Kind::PermImpl, rt.contracts.config.impl_address, &["PermissionsInitialized"], "implementation contract network boot", handler)
}
