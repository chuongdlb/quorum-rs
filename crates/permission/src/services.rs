//! The service objects of `permission/v1/contract.go` and `permission/v2/contract.go` (`Role`,
//! `Org`, `Node`, `Account`, `Audit`): the transactions of the `quorumPermission_*` API against
//! the interface contract, and the pending operation checks.
//!
//! The two models differ in the node arguments (V1 passes the enode URL, V2 the parts of it
//! `GetNodeDetails` splits it into) and in the access type limit of a new role (3 and 7).

use num_bigint::BigInt;
use quorum_accounts::abi::bind::TransactOpts;
use quorum_accounts::abi::Value;
use quorum_common::Address;
use quorum_ethapi::args::SendTxArgs;
use quorum_types::Transaction;

use crate::contracts::{get_node_details_opt, Version};
use crate::ctrl::PermissionCtrl;

/// Go `ptype.TxArgs`: the arguments of a permission action.
#[derive(Clone, Debug, Default)]
pub struct TxArgs {
    pub org_id: String,
    pub p_org_id: String,
    pub url: String,
    pub role_id: String,
    pub is_voter: bool,
    pub is_admin: bool,
    pub acct_id: Address,
    pub access_type: u8,
    pub action: u8,
    pub txa: SendTxArgs,
}

/// Go `PermAction`: the actions of the permission contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermAction {
    AddOrg,
    ApproveOrg,
    AddSubOrg,
    UpdateOrgStatus,
    ApproveOrgStatus,
    AddNode,
    UpdateNodeStatus,
    AssignAdminRole,
    ApproveAdminRole,
    AddNewRole,
    RemoveRole,
    AddAccountToOrg,
    ChangeAccountRole,
    UpdateAccountStatus,
    InitiateNodeRecovery,
    InitiateAccountRecovery,
    ApproveNodeRecovery,
    ApproveAccountRecovery,
}

impl PermAction {
    /// The integer Go logs for the action (`iota` order).
    pub fn number(self) -> i64 {
        self as i64
    }
}

fn uv(n: u64) -> Value {
    Value::uint(n)
}

fn big(n: u8) -> Value {
    Value::Uint(BigInt::from(n as i64))
}

impl PermissionCtrl {
    /// `getNodeDetails(url, isRaft, useDns)` of the service objects: `UseDns` is `isRaft` there
    /// (`getContractBackend`).
    pub(crate) fn node_parts(&self, url: &str) -> Result<(String, String, u16, u16), String> {
        let is_raft = self.is_raft();
        get_node_details_opt(url, is_raft, is_raft)
    }

    /// The node arguments of an interface method: V1 the URL, V2 `(enodeId, ip, port, raftport)`.
    fn node_args(&self, url: &str) -> Result<Vec<Value>, String> {
        match self.version {
            Version::V1 => Ok(vec![url.into()]),
            Version::V2 => {
                let (id, ip, port, rport) = self.node_parts(url)?;
                Ok(vec![Value::String(id), Value::String(ip), uv(port as u64), uv(rport as u64)])
            }
        }
    }

    /// The call of the action on the `PermInterfaceSession` with the caller's transaction options
    /// (`Role`, `Org`, `Node` and `Account` of the models).
    pub(crate) fn exec_action(&self, opts: &mut TransactOpts, action: PermAction, a: &TxArgs) -> Result<Transaction, String> {
        let rt = self.runtime()?;
        let c = &rt.contracts;
        let s = |x: &str| Value::String(x.to_string());
        let addr = Value::Address(a.acct_id);
        let mut args: Vec<Value>;
        let method: &str;
        match action {
            PermAction::RemoveRole => {
                method = "removeRole";
                args = vec![s(&a.role_id), s(&a.org_id)];
            }
            PermAction::AddNewRole => {
                let limit = if self.version == Version::V1 { 3 } else { 7 };
                if a.access_type > limit {
                    return Err("invalid access type given".to_string());
                }
                method = "addNewRole";
                args = vec![s(&a.role_id), s(&a.org_id), big(a.access_type), Value::Bool(a.is_voter), Value::Bool(a.is_admin)];
            }
            PermAction::ApproveOrgStatus => {
                method = "approveOrgStatus";
                args = vec![s(&a.org_id), big(a.action)];
            }
            PermAction::UpdateOrgStatus => {
                method = "updateOrgStatus";
                args = vec![s(&a.org_id), big(a.action)];
            }
            PermAction::ApproveOrg => {
                method = "approveOrg";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
                args.push(addr);
            }
            PermAction::AddSubOrg => {
                method = "addSubOrg";
                args = vec![s(&a.p_org_id), s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
            }
            PermAction::AddOrg => {
                method = "addOrg";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
                args.push(addr);
            }
            PermAction::ApproveNodeRecovery => {
                method = "approveBlacklistedNodeRecovery";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
            }
            PermAction::InitiateNodeRecovery => {
                method = "startBlacklistedNodeRecovery";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
            }
            PermAction::AddNode => {
                method = "addNode";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
            }
            PermAction::UpdateNodeStatus => {
                method = "updateNodeStatus";
                args = vec![s(&a.org_id)];
                args.extend(self.node_args(&a.url)?);
                args.push(big(a.action));
            }
            PermAction::AddAccountToOrg | PermAction::ChangeAccountRole => {
                method = "assignAccountRole";
                args = vec![addr, s(&a.org_id), s(&a.role_id)];
            }
            PermAction::UpdateAccountStatus => {
                method = "updateAccountStatus";
                args = vec![s(&a.org_id), addr, big(a.action)];
            }
            PermAction::InitiateAccountRecovery => {
                method = "startBlacklistedAccountRecovery";
                args = vec![s(&a.org_id), addr];
            }
            PermAction::ApproveAccountRecovery => {
                method = "approveBlacklistedAccountRecovery";
                args = vec![s(&a.org_id), addr];
            }
            PermAction::ApproveAdminRole => {
                method = "approveAdminRole";
                args = vec![s(&a.org_id), addr];
            }
            PermAction::AssignAdminRole => {
                method = "assignAdminRole";
                args = vec![s(&a.org_id), addr, s(&a.role_id)];
            }
        }
        c.interface_transact(opts, method, &args)
    }

    /// `Audit.ValidatePendingOp`: the pending operation of `auth_org` is exactly this one. V2
    /// compares the enode id of the URL, V1 the URL itself.
    pub(crate) fn validate_pending_op_contract(&self, auth_org: &str, org_id: &str, url: &str, account: &Address, pending_op: i64) -> bool {
        let rt = match self.runtime() {
            Ok(r) => r,
            Err(_) => return false,
        };
        let compare_url = match self.version {
            Version::V1 => url.to_string(),
            Version::V2 => {
                if url.is_empty() {
                    String::new()
                } else {
                    match self.node_parts(url) {
                        Ok((id, ..)) => id,
                        Err(e) => {
                            log::error!("permission: encountered error while checking for pending operations err={e}");
                            return false;
                        }
                    }
                }
            }
        };
        match rt.contracts.get_pending_op(auth_org) {
            Ok(p) => crate::contracts::int64_of(&p.op) == pending_op && p.org_id == org_id && p.url == compare_url && p.account == *account,
            Err(_) => false,
        }
    }

    /// `Audit.CheckPendingOp`
    pub(crate) fn check_pending_op_contract(&self, org_id: &str) -> bool {
        match self.runtime().and_then(|rt| rt.contracts.get_pending_op(org_id)) {
            Ok(p) => crate::contracts::int64_of(&p.op) != 0,
            Err(_) => false,
        }
    }
}
