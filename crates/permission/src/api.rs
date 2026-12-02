//! `permission/api.go`: the `quorumPermission_*` RPC API.
//!
//! Every method of Go's `QuorumControlsAPI` is here with the same name, arguments, validation
//! order, error texts and result shape. Go's nil dereferences (an RPC method that panics is
//! answered with "method handler crashed") are reproduced as that error.

use std::sync::Arc;

use num_bigint::BigInt;
use quorum_common::{Address, U256};
use quorum_ethapi::args::SendTxArgs;
use quorum_p2p::enode::parse_v4;
use quorum_rpc::{Error, Service};

use crate::config::*;
use crate::core::*;
use crate::ctrl::PermissionCtrl;
use crate::services::{PermAction, TxArgs};

const ACTION_SUCCESS: &str = "Action completed successfully";
const CRASHED: &str = "method handler crashed";

type ApiResult<T> = Result<T, Error>;

/// A validation failure: an error text, or `Crash` for a Go nil dereference.
#[derive(Debug)]
enum Fail {
    Msg(String),
    Crash,
}

impl From<&str> for Fail {
    fn from(s: &str) -> Fail {
        Fail::Msg(s.to_string())
    }
}

impl From<String> for Fail {
    fn from(s: String) -> Fail {
        Fail::Msg(s)
    }
}

impl From<Fail> for Error {
    fn from(f: Fail) -> Error {
        match f {
            Fail::Msg(s) => Error::Other(s),
            Fail::Crash => Error::Other(CRASHED.to_string()),
        }
    }
}

type V = Result<(), Fail>;

/// `isStringAlphaNumeric`: `^[a-zA-Z0-9_-]*$`
fn is_string_alpha_numeric(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// NodeUpdateAction, AccountUpdateAction and OrgUpdateAction
const SUSPEND: u8 = 1;
const ACTIVATE_SUSPENDED: u8 = 2;
const BLACKLIST: u8 = 3;
const RECOVER_BLACKLISTED: u8 = 4;
const APPROVE_BLACKLISTED_RECOVERY: u8 = 5;

/// Go `QuorumControlsAPI`.
#[derive(Clone)]
pub struct QuorumControlsApi {
    ctrl: Arc<PermissionCtrl>,
}

impl QuorumControlsApi {
    /// `NewQuorumControlsAPI`
    pub fn new(ctrl: Arc<PermissionCtrl>) -> QuorumControlsApi {
        QuorumControlsApi { ctrl }
    }

    fn core(&self) -> &PermissionCore {
        &self.ctrl.core
    }

    pub fn org_list(&self) -> Vec<OrgInfo> {
        self.core().org_info_map().get_org_list()
    }

    pub fn node_list(&self) -> Vec<NodeInfo> {
        self.core().node_info_map().get_node_list()
    }

    pub fn role_list(&self) -> Vec<RoleInfo> {
        self.core().role_info_map().get_role_list()
    }

    pub fn acct_list(&self) -> Vec<AccountInfo> {
        self.core().acct_info_map().get_acct_list()
    }

    pub fn get_org_details(&self, org_id: String) -> ApiResult<OrgDetailInfo> {
        let org = self.core().org_info_map().get_org(&org_id).map_err(Error::Other)?;
        let acct: Vec<AccountInfo> = self.acct_list().into_iter().filter(|a| a.org_id == org_id).collect();
        let role: Vec<RoleInfo> = self.role_list().into_iter().filter(|a| a.org_id == org_id).collect();
        let node: Vec<NodeInfo> = self.node_list().into_iter().filter(|a| a.org_id == org_id).collect();
        fn opt<T>(v: Vec<T>) -> Option<Vec<T>> {
            if v.is_empty() {
                None
            } else {
                Some(v)
            }
        }
        // `GetOrg` ran twice in Go; the record is the same.
        Ok(OrgDetailInfo { node_list: opt(node), role_list: opt(role), acct_list: opt(acct), sub_org_list: org.sub_org_list })
    }

    fn report_exec_error(&self, action: PermAction, err: String) -> ApiResult<String> {
        log::error!("Failed to execute permission action action={} err={err}", action.number());
        Err(Error::Other(format!("failed to execute permissions action: {err}")))
    }

    /// The common shape of the state changing methods: the signing parameters of the caller
    /// (`NewPermission*Service`), the validation, and the transaction.
    fn run(&self, action: PermAction, args: TxArgs, validate: impl FnOnce(&Self, &TxArgs) -> V) -> ApiResult<String> {
        let mut opts = self.ctrl.get_tx_params(&args.txa).map_err(Error::Other)?;
        validate(self, &args)?;
        match self.ctrl.exec_action(&mut opts, action, &args) {
            Ok(tx) => {
                log::debug!("executed permission action action={} tx={:?}", action.number(), tx.hash());
                Ok(ACTION_SUCCESS.to_string())
            }
            Err(e) => self.report_exec_error(action, e),
        }
    }

    pub fn add_org(&self, org_id: String, url: String, acct: Address, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::AddOrg, args, |q, a| q.val_add_org(a))
    }

    pub fn add_sub_org(&self, porg_id: String, org_id: String, url: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { p_org_id: porg_id, org_id, url, txa, ..Default::default() };
        self.run(PermAction::AddSubOrg, args, |q, a| q.val_add_sub_org(a))
    }

    pub fn approve_org(&self, org_id: String, url: String, acct: Address, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::ApproveOrg, args, |q, a| q.val_approve_org(a))
    }

    pub fn update_org_status(&self, org_id: String, status: u8, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, action: status, txa, ..Default::default() };
        self.run(PermAction::UpdateOrgStatus, args, |q, a| q.val_update_org_status(a))
    }

    pub fn add_node(&self, org_id: String, url: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url, txa, ..Default::default() };
        self.run(PermAction::AddNode, args, |q, a| q.val_add_node(a))
    }

    pub fn update_node_status(&self, org_id: String, url: String, action: u8, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url, action, txa, ..Default::default() };
        self.run(PermAction::UpdateNodeStatus, args, |q, a| q.val_update_node_status(a, PermAction::UpdateNodeStatus))
    }

    pub fn approve_org_status(&self, org_id: String, status: u8, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, action: status, txa, ..Default::default() };
        self.run(PermAction::ApproveOrgStatus, args, |q, a| q.val_approve_org_status(a))
    }

    pub fn assign_admin_role(&self, org_id: String, acct: Address, role_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, acct_id: acct, role_id, txa, ..Default::default() };
        self.run(PermAction::AssignAdminRole, args, |q, a| q.val_assign_admin_role(a))
    }

    pub fn approve_admin_role(&self, org_id: String, acct: Address, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::ApproveAdminRole, args, |q, a| q.val_approve_admin_role(a))
    }

    pub fn add_new_role(&self, org_id: String, role_id: String, access: u8, is_voter: bool, is_admin: bool, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, role_id, access_type: access, is_voter, is_admin, txa, ..Default::default() };
        self.run(PermAction::AddNewRole, args, |q, a| q.val_add_new_role(a))
    }

    pub fn remove_role(&self, org_id: String, role_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, role_id, txa, ..Default::default() };
        self.run(PermAction::RemoveRole, args, |q, a| q.val_remove_role(a))
    }

    pub fn add_account_to_org(&self, acct: Address, org_id: String, role_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, role_id, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::AddAccountToOrg, args, |q, a| q.val_assign_role(a))
    }

    pub fn change_account_role(&self, acct: Address, org_id: String, role_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, role_id, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::ChangeAccountRole, args, |q, a| q.val_assign_role(a))
    }

    pub fn update_account_status(&self, org_id: String, acct: Address, status: u8, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, acct_id: acct, action: status, txa, ..Default::default() };
        self.run(PermAction::UpdateAccountStatus, args, |q, a| q.val_update_account_status(a, PermAction::UpdateAccountStatus))
    }

    pub fn recover_black_listed_node(&self, org_id: String, enode_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url: enode_id, txa, ..Default::default() };
        self.run(PermAction::InitiateNodeRecovery, args, |q, a| q.val_recover_node(a, PermAction::InitiateNodeRecovery))
    }

    pub fn approve_black_listed_node_recovery(&self, org_id: String, enode_id: String, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, url: enode_id, txa, ..Default::default() };
        self.run(PermAction::ApproveNodeRecovery, args, |q, a| q.val_recover_node(a, PermAction::ApproveNodeRecovery))
    }

    pub fn recover_black_listed_account(&self, org_id: String, acct: Address, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::InitiateAccountRecovery, args, |q, a| q.val_recover_account(a, PermAction::InitiateAccountRecovery))
    }

    pub fn approve_black_listed_account_recovery(&self, org_id: String, acct: Address, txa: SendTxArgs) -> ApiResult<String> {
        let args = TxArgs { org_id, acct_id: acct, txa, ..Default::default() };
        self.run(PermAction::ApproveAccountRecovery, args, |q, a| q.val_recover_account(a, PermAction::ApproveAccountRecovery))
    }

    /// `TransactionAllowed`: the decision the node takes for the transaction (false on any error).
    pub fn transaction_allowed(&self, txa: SendTxArgs) -> bool {
        let to_u256 = |b: &Option<quorum_common::hexutil::Big>| b.as_ref().and_then(|v| v.to_u256()).unwrap_or(U256::ZERO);
        let value = to_u256(&txa.value);
        let gas_price = to_u256(&txa.gas_price);
        let gas_limit = U256::from(txa.gas.as_ref().map(|g| g.0 as i64 as u64).unwrap_or(0));
        let to = txa.to.unwrap_or_default();
        let payload = txa.data.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        let tt = if txa.to.is_none() {
            TransactionType::CONTRACT_DEPLOY
        } else if txa.data.is_some() {
            TransactionType::CONTRACT_CALL
        } else {
            TransactionType::VALUE_TRANSFER
        };
        self.core().is_transaction_allowed(&txa.from, &to, &value, &gas_price, &gas_limit, &payload, tt).is_ok()
    }

    /// `ConnectionAllowed`
    pub fn connection_allowed(&self, enode_id: String, ip: String, port: u16, raft_port: u16) -> bool {
        self.ctrl.connection_allowed(&enode_id, &ip, port, raft_port).unwrap_or(false)
    }

    // ----- validations -----

    fn cfg(&self) -> &PermissionConfig {
        &self.ctrl.config
    }

    /// `isNetworkAdmin`
    fn is_network_admin(&self, account: &Address) -> bool {
        matches!(self.core().acct_info_map().get_account(account), Ok(Some(a)) if a.role_id == self.cfg().nw_admin_role)
    }

    /// `isOrgAdmin`
    fn is_org_admin(&self, account: &Address, org_id: &str) -> V {
        let org = self.core().org_info_map().get_org(org_id)?;
        let ac = match self.core().acct_info_map().get_account(account) {
            Ok(Some(a)) => a,
            _ => return Err(ERR_NOT_ORG_ADMIN.into()),
        };
        // check if the account is network admin
        if !(ac.is_org_admin && (ac.org_id == org_id || ac.org_id == org.ultimate_parent)) {
            return Err(ERR_NOT_ORG_ADMIN.into());
        }
        Ok(())
    }

    /// `validateOrg`: `Ok` when the org may be created.
    fn validate_org(&self, org_id: &str, p_org_id: &str) -> V {
        let orgs = self.core().org_info_map();
        if !p_org_id.is_empty() {
            if orgs.get_org(p_org_id).is_err() {
                return Err(ERR_INVALID_PARENT_ORG.into());
            }
            let loc = format!("{p_org_id}.{org_id}");
            if orgs.get_org(&loc).is_ok() {
                return Err(ERR_ORG_EXISTS.into());
            }
        } else if orgs.get_org(org_id).is_ok() {
            return Err(ERR_ORG_EXISTS.into());
        }
        Ok(())
    }

    fn validate_pending_op(&self, auth_org: &str, org_id: &str, url: &str, account: &Address, pending_op: i64) -> bool {
        self.ctrl.validate_pending_op_contract(auth_org, org_id, url, account, pending_op)
    }

    fn check_pending_op(&self, org_id: &str) -> bool {
        self.ctrl.check_pending_op_contract(org_id)
    }

    fn check_org_status(&self, org_id: &str, op: u8) -> V {
        let org = match self.core().org_info_map().get_org(org_id) {
            Ok(o) => o,
            Err(_) => return Err(ERR_ORG_DOES_NOT_EXISTS.into()),
        };
        // check if its a master org. operation is allowed only if its a master org
        if org.level != BigInt::from(1) {
            return Err(ERR_NOT_MASTER_ORG.into());
        }
        if !((op == 1 && org.status == OrgStatus::APPROVED) || (op == 2 && org.status == OrgStatus::SUSPENDED)) {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        Ok(())
    }

    fn val_node_status_change(&self, org_id: &str, url: &str, op: u8, perm_action: PermAction) -> V {
        // validates if the enode is linked the passed organization
        // validate node id and if the status change can happen
        if url.is_empty() {
            return Err(ERR_INVALID_NODE.into());
        }
        if let Err(Fail::Msg(m)) = self.val_node_details(url) {
            if m != ERR_NODE_PRESENT {
                return Err(Fail::Msg(m));
            }
        }
        let node = self.core().node_info_map().get_node_by_url(url)?;
        if node.org_id != org_id {
            return Err(ERR_NODE_ORG_MISMATCH.into());
        }
        if node.status == NodeStatus::BLACKLISTED && op != RECOVER_BLACKLISTED {
            return Err(ERR_BLACKLISTED_NODE.into());
        }
        // validate the op and node status and check if the op can be performed
        if (perm_action == PermAction::UpdateNodeStatus && (op != SUSPEND && op != ACTIVATE_SUSPENDED && op != BLACKLIST))
            || (perm_action == PermAction::InitiateNodeRecovery && op != RECOVER_BLACKLISTED)
            || (perm_action == PermAction::ApproveNodeRecovery && op != APPROVE_BLACKLISTED_RECOVERY)
        {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        if (op == SUSPEND && node.status != NodeStatus::APPROVED)
            || (op == ACTIVATE_SUSPENDED && node.status != NodeStatus::DEACTIVATED)
            || (op == BLACKLIST && node.status == NodeStatus::RECOVERY_INITIATED)
            || (op == RECOVER_BLACKLISTED && node.status != NodeStatus::BLACKLISTED)
            || (op == APPROVE_BLACKLISTED_RECOVERY && node.status != NodeStatus::RECOVERY_INITIATED)
        {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        Ok(())
    }

    fn validate_role(&self, org_id: &str, role_id: &str) -> bool {
        if self.core().role_info_map().get_role(org_id, role_id).is_err() {
            return false;
        }
        let org = match self.core().org_info_map().get_org(org_id) {
            Ok(o) => o,
            Err(_) => return false,
        };
        match self.core().role_info_map().get_role(&org.ultimate_parent, role_id) {
            Ok(r) => r.active,
            Err(_) => false,
        }
    }

    fn val_account_status_change(&self, org_id: &str, account: &Address, perm_action: PermAction, op: u8) -> V {
        // validates if the enode is linked the passed organization
        // (`ac` is nil without an error when the account is unknown: Go dereferences it)
        let ac = self.core().acct_info_map().get_account(account)?.ok_or(Fail::Crash)?;
        let cfg = self.cfg();
        if ac.is_org_admin && (ac.role_id == cfg.nw_admin_role || ac.role_id == cfg.org_admin_role) && (op == 1 || op == 3) {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        if ac.org_id != org_id {
            return Err(ERR_ORG_NOT_OWNER.into());
        }
        if (perm_action == PermAction::UpdateAccountStatus && (op != SUSPEND && op != ACTIVATE_SUSPENDED && op != BLACKLIST))
            || (perm_action == PermAction::InitiateAccountRecovery && op != RECOVER_BLACKLISTED)
            || (perm_action == PermAction::ApproveAccountRecovery && op != APPROVE_BLACKLISTED_RECOVERY)
        {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        if ac.status == AcctStatus::BLACKLISTED && op != RECOVER_BLACKLISTED {
            return Err(ERR_BLACKLISTED_ACCOUNT.into());
        }
        if (op == SUSPEND && ac.status != AcctStatus::ACTIVE)
            || (op == ACTIVATE_SUSPENDED && ac.status != AcctStatus::SUSPENDED)
            || (op == BLACKLIST && ac.status == AcctStatus::RECOVERY_INITIATED)
            || (op == RECOVER_BLACKLISTED && ac.status != AcctStatus::BLACKLISTED)
            || (op == APPROVE_BLACKLISTED_RECOVERY && ac.status != AcctStatus::RECOVERY_INITIATED)
        {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        Ok(())
    }

    fn check_org_admin_exists(&self, org_id: &str, role_id: &str, account: &Address) -> V {
        if let Ok(Some(ac)) = self.core().acct_info_map().get_account(account) {
            if ac.org_id != org_id {
                return Err(ERR_ACCOUNT_IN_USE.into());
            }
            if !role_id.is_empty() && role_id == self.cfg().org_admin_role && ac.is_org_admin {
                return Err(ERR_ACCOUNT_ORG_ADMIN.into());
            }
        }
        Ok(())
    }

    fn val_sub_org_breadth_depth(&self, porg_id: &str) -> V {
        let org = match self.core().org_info_map().get_org(porg_id) {
            Ok(o) => o,
            Err(_) => return Err(ERR_OP_NOT_ALLOWED.into()),
        };
        let cfg = self.cfg();
        // `SubOrgDepth` and `SubOrgBreadth` are never nil in a configuration that was parsed
        let depth = cfg.sub_org_depth.as_ref().ok_or(Fail::Crash)?;
        let breadth = cfg.sub_org_breadth.as_ref().ok_or(Fail::Crash)?;
        if *depth == org.level {
            return Err(ERR_MAX_DEPTH.into());
        }
        if *breadth == BigInt::from(org.sub_org_list.as_ref().map(|l| l.len()).unwrap_or(0) as i64) {
            return Err(ERR_MAX_BREADTH.into());
        }
        Ok(())
    }

    fn check_node_exists(&self, url: &str, enode_id: &str) -> bool {
        if self.core().node_info_map().get_node_by_url(url).is_ok() {
            return true;
        }
        // check if the same nodeid is in use with different port numbers
        for n in self.core().node_info_map().get_node_list() {
            if let Ok(det) = parse_v4(&n.url) {
                if det.enode_id() == enode_id {
                    return true;
                }
            }
        }
        false
    }

    fn val_node_details(&self, url: &str) -> V {
        // validate node id and
        if !url.is_empty() {
            let det = parse_v4(url).map_err(|_| Fail::from(ERR_INVALID_NODE))?;
            if self.ctrl.is_raft() && !self.ctrl.use_dns && !det.host().is_empty() {
                return Err(ERR_HOST_NAME_NOT_SUPPORTED.into());
            }
            // check if node already there
            if self.check_node_exists(url, &det.enode_id()) {
                return Err(ERR_NODE_PRESENT.into());
            }
        }
        Ok(())
    }

    // all validations for add org operation
    fn val_add_org(&self, a: &TxArgs) -> V {
        // check if the org id contains "."
        if a.org_id.is_empty() || a.url.is_empty() || a.acct_id == Address::default() {
            return Err(ERR_INVALID_INPUT.into());
        }
        if !is_string_alpha_numeric(&a.org_id) {
            return Err(ERR_INVALID_ORG_NAME.into());
        }
        // check if caller is network admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        // check if any previous op is pending approval for network admin
        if self.check_pending_op(&self.cfg().nw_admin_org) {
            return Err(ERR_PENDING_APPROVALS.into());
        }
        // check if org already exists
        self.validate_org(&a.org_id, "")?;
        // validate node id and
        self.val_node_details(&a.url)?;
        // check if account is already part of another org
        self.check_org_admin_exists(&a.org_id, "", &a.acct_id)
    }

    fn val_approve_org(&self, a: &TxArgs) -> V {
        // check caller is network admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        // check if anything pending approval
        if !self.validate_pending_op(&self.cfg().nw_admin_org, &a.org_id, &a.url, &a.acct_id, 1) {
            return Err(ERR_NOTHING_TO_APPROVE.into());
        }
        Ok(())
    }

    fn val_add_sub_org(&self, a: &TxArgs) -> V {
        // check if the org id contains "."
        if a.org_id.is_empty() {
            return Err(ERR_INVALID_INPUT.into());
        }
        if !is_string_alpha_numeric(&a.org_id) {
            return Err(ERR_INVALID_ORG_NAME.into());
        }
        // check if caller is network admin
        self.is_org_admin(&a.txa.from, &a.p_org_id)?;
        // check if org already exists
        self.validate_org(&a.org_id, &a.p_org_id)?;
        self.val_sub_org_breadth_depth(&a.p_org_id)?;
        self.val_node_details(&a.url)
    }

    fn val_update_org_status(&self, a: &TxArgs) -> V {
        // check if called is network admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        if a.action != SUSPEND && a.action != ACTIVATE_SUSPENDED {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        // check if passed org id is network admin org. update should not be allowed
        if a.org_id == self.cfg().nw_admin_org {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        // check if status update can be performed. Org should be approved for suspension
        self.check_org_status(&a.org_id, a.action)
    }

    fn val_approve_org_status(&self, a: &TxArgs) -> V {
        // check if called is network admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        // check if anything is pending approval
        let pending_op = match a.action {
            1 => 2,
            2 => 3,
            _ => return Err(ERR_OP_NOT_ALLOWED.into()),
        };
        if !self.validate_pending_op(&self.cfg().nw_admin_org, &a.org_id, "", &Address::default(), pending_op) {
            return Err(ERR_NOTHING_TO_APPROVE.into());
        }
        Ok(())
    }

    fn val_add_node(&self, a: &TxArgs) -> V {
        if a.url.is_empty() {
            return Err(ERR_INVALID_INPUT.into());
        }
        // check if caller is network admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        self.val_node_details(&a.url)
    }

    fn val_update_node_status(&self, a: &TxArgs, perm_action: PermAction) -> V {
        // check if org admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        // validation status change is with in allowed set
        self.val_node_status_change(&a.org_id, &a.url, a.action, perm_action)
    }

    fn val_assign_admin_role(&self, a: &TxArgs) -> V {
        if a.acct_id == Address::default() {
            return Err(ERR_INVALID_INPUT.into());
        }
        // check if caller is network admin
        let cfg = self.cfg();
        if a.role_id != cfg.org_admin_role && a.role_id != cfg.nw_admin_role {
            return Err(ERR_OP_NOT_ALLOWED.into());
        }
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        if self.validate_org(&a.org_id, "").is_ok() {
            return Err(ERR_ORG_DOES_NOT_EXISTS.into());
        }
        // check if account is already part of another org
        match self.check_org_admin_exists(&a.org_id, &a.role_id, &a.acct_id) {
            Err(Fail::Msg(m)) if m != ERR_ORG_ADMIN_EXISTS => Err(Fail::Msg(m)),
            Err(Fail::Crash) => Err(Fail::Crash),
            _ => Ok(()),
        }
    }

    fn val_approve_admin_role(&self, a: &TxArgs) -> V {
        // check if caller is network admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        // check if account is valid
        let ac = match self.core().acct_info_map().get_account(&a.acct_id) {
            Ok(Some(ac)) => ac,
            _ => return Err(ERR_INVALID_ACCOUNT.into()),
        };
        // validate pending op
        if !self.validate_pending_op(&self.cfg().nw_admin_org, &ac.org_id, "", &a.acct_id, 4) {
            return Err(ERR_NOTHING_TO_APPROVE.into());
        }
        Ok(())
    }

    fn val_add_new_role(&self, a: &TxArgs) -> V {
        if a.role_id.is_empty() {
            return Err(ERR_INVALID_INPUT.into());
        }
        // check if caller is network admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        // validate if role is already present
        if self.core().role_info_map().get_role(&a.org_id, &a.role_id).is_ok() {
            return Err(ERR_ROLE_EXISTS.into());
        }
        Ok(())
    }

    fn val_remove_role(&self, a: &TxArgs) -> V {
        // check if caller is network admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        // admin roles cannot be removed
        let cfg = self.cfg();
        if a.role_id == cfg.org_admin_role || a.role_id == cfg.nw_admin_role {
            return Err(ERR_ADMIN_ROLES.into());
        }
        // check if role is alraedy inactive
        match self.core().role_info_map().get_role(&a.org_id, &a.role_id) {
            Err(_) => return Err(ERR_INVALID_ROLE.into()),
            Ok(r) if !r.active => return Err(ERR_INACTIVE_ROLE.into()),
            Ok(_) => {}
        }
        // check if the role has active accounts. if yes operations should not be allowed
        if !self.core().get_acct_list_role(&a.org_id, &a.role_id).is_empty() {
            return Err(ERR_ROLE_ACTIVE.into());
        }
        Ok(())
    }

    fn val_assign_role(&self, a: &TxArgs) -> V {
        if a.acct_id == Address::default() {
            return Err(ERR_INVALID_INPUT.into());
        }
        let cfg = self.cfg();
        if a.role_id == cfg.org_admin_role || a.role_id == cfg.nw_admin_role {
            return Err(ERR_INVALID_ROLE.into());
        }
        // check if caller is network admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        // check if the role is valid
        if !self.validate_role(&a.org_id, &a.role_id) {
            return Err(ERR_INVALID_ROLE.into());
        }
        // check if the account is part of another org
        if let Ok(Some(ac)) = self.core().acct_info_map().get_account(&a.acct_id) {
            if ac.org_id != a.org_id {
                return Err(ERR_ACCOUNT_IN_USE.into());
            }
        }
        Ok(())
    }

    fn val_update_account_status(&self, a: &TxArgs, perm_action: PermAction) -> V {
        // check if the caller is org admin
        self.is_org_admin(&a.txa.from, &a.org_id)?;
        // validation status change is with in allowed set
        self.val_account_status_change(&a.org_id, &a.acct_id, perm_action, a.action)
    }

    fn val_recover_node(&self, a: &TxArgs, action: PermAction) -> V {
        // check if the caller is org admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        // validate inputs - org id is valid, node is valid and in blacklisted state
        match self.validate_org(&a.org_id, "") {
            // `err.Error()` of a nil error
            Ok(()) => return Err(Fail::Crash),
            Err(Fail::Msg(m)) if m != ERR_ORG_EXISTS => return Err(ERR_INVALID_ORG_NAME.into()),
            Err(Fail::Crash) => return Err(Fail::Crash),
            Err(_) => {}
        }
        if action == PermAction::InitiateNodeRecovery {
            self.val_node_status_change(&a.org_id, &a.url, 4, PermAction::InitiateAccountRecovery)?;
            // check no pending approval items
            if self.check_pending_op(&self.cfg().nw_admin_org) {
                return Err(ERR_PENDING_APPROVALS.into());
            }
        } else {
            // validate inputs - org id is valid, Node is valid pending recovery state
            self.val_node_status_change(&a.org_id, &a.url, 5, PermAction::ApproveNodeRecovery)?;
            if !self.validate_pending_op(&self.cfg().nw_admin_org, &a.org_id, &a.url, &Address::default(), 5) {
                return Err(ERR_NOTHING_TO_APPROVE.into());
            }
        }
        Ok(())
    }

    fn val_recover_account(&self, a: &TxArgs, action: PermAction) -> V {
        // check if the caller is org admin
        if !self.is_network_admin(&a.txa.from) {
            return Err(ERR_NOT_NETWORK_ADMIN.into());
        }
        let op_action = if action == PermAction::InitiateAccountRecovery { RECOVER_BLACKLISTED } else { APPROVE_BLACKLISTED_RECOVERY };
        self.val_account_status_change(&a.org_id, &a.acct_id, action, op_action)?;
        if action == PermAction::InitiateAccountRecovery && self.check_pending_op(&self.cfg().nw_admin_org) {
            return Err(ERR_PENDING_APPROVALS.into());
        }
        if action == PermAction::ApproveAccountRecovery && !self.validate_pending_op(&self.cfg().nw_admin_org, &a.org_id, "", &a.acct_id, 6) {
            return Err(ERR_NOTHING_TO_APPROVE.into());
        }
        Ok(())
    }

    /// The RPC service (`Namespace: "quorumPermission", Version: "1.0", Public: true`).
    pub fn service(&self) -> Service {
        let mut s = Service::named("*permission.QuorumControlsAPI");
        macro_rules! reg {
            ($name:expr, $method:ident, ($($arg:ident: $t:ty),*)) => {{
                let a = self.clone();
                s = s.method($name, move |$($arg: $t),*| Ok::<_, Error>(a.$method($($arg),*)));
            }};
            ($name:expr, $method:ident, ($($arg:ident: $t:ty),*), try) => {{
                let a = self.clone();
                s = s.method($name, move |$($arg: $t),*| a.$method($($arg),*));
            }};
        }
        reg!("orgList", org_list, ());
        reg!("nodeList", node_list, ());
        reg!("roleList", role_list, ());
        reg!("acctList", acct_list, ());
        reg!("getOrgDetails", get_org_details, (o: String), try);
        reg!("addOrg", add_org, (o: String, u: String, a1: Address, t: SendTxArgs), try);
        reg!("addSubOrg", add_sub_org, (p: String, o: String, u: String, t: SendTxArgs), try);
        reg!("approveOrg", approve_org, (o: String, u: String, a1: Address, t: SendTxArgs), try);
        reg!("updateOrgStatus", update_org_status, (o: String, st: u8, t: SendTxArgs), try);
        reg!("addNode", add_node, (o: String, u: String, t: SendTxArgs), try);
        reg!("updateNodeStatus", update_node_status, (o: String, u: String, ac: u8, t: SendTxArgs), try);
        reg!("approveOrgStatus", approve_org_status, (o: String, st: u8, t: SendTxArgs), try);
        reg!("assignAdminRole", assign_admin_role, (o: String, a1: Address, r: String, t: SendTxArgs), try);
        reg!("approveAdminRole", approve_admin_role, (o: String, a1: Address, t: SendTxArgs), try);
        reg!("addNewRole", add_new_role, (o: String, r: String, ac: u8, v: bool, ad: bool, t: SendTxArgs), try);
        reg!("removeRole", remove_role, (o: String, r: String, t: SendTxArgs), try);
        reg!("addAccountToOrg", add_account_to_org, (a1: Address, o: String, r: String, t: SendTxArgs), try);
        reg!("changeAccountRole", change_account_role, (a1: Address, o: String, r: String, t: SendTxArgs), try);
        reg!("updateAccountStatus", update_account_status, (o: String, a1: Address, st: u8, t: SendTxArgs), try);
        reg!("recoverBlackListedNode", recover_black_listed_node, (o: String, e: String, t: SendTxArgs), try);
        reg!("approveBlackListedNodeRecovery", approve_black_listed_node_recovery, (o: String, e: String, t: SendTxArgs), try);
        reg!("recoverBlackListedAccount", recover_black_listed_account, (o: String, a1: Address, t: SendTxArgs), try);
        reg!("approveBlackListedAccountRecovery", approve_black_listed_account_recovery, (o: String, a1: Address, t: SendTxArgs), try);
        reg!("transactionAllowed", transaction_allowed, (t: SendTxArgs));
        reg!("connectionAllowed", connection_allowed, (e: String, ip: String, p: u16, rp: u16));
        s
    }
}
