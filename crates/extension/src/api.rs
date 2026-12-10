//! `extension/api.go` and `proxy_api.go`: the `quorumExtension_*` RPC API.

use std::sync::Arc;

use quorum_accounts::abi::bind::CallOpts;
use quorum_common::{Address, Hash};
use quorum_ethapi::args::SendTxArgs;
use quorum_ethapi::backend::ApiError;
use quorum_ethapi::tx_api::ProxyClient;
use quorum_multitenancy::{is_authorized, PrivateStateSecurityAttribute, ERR_NOT_AUTHORIZED};
use quorum_rpc::{CallContext, Service};
use quorum_rpc::security::PreAuthenticatedToken;
use quorum_types::PrivateStateIdentifier;

use crate::backend::{check_address_in_list, generate_uuid, PrivacyService};
use crate::types::ExtensionContract;

const ERR_NOT_ACCEPTOR: &str = "account is not acceptor of this extension request";
const ERR_NOT_CREATOR: &str = "account is not the creator of this extension request";

const EXTENSION_COMPLETED: &str = "DONE";
const EXTENSION_IN_PROGRESS: &str = "ACTIVE";

/// `permission/core.CheckIfAdminAccount`: in permissioned mode with the new permissions model
/// (the permission contracts) only the admin accounts of an organisation can start and accept an
/// extension; in any other mode every account is one.
pub trait AdminChecker: Send + Sync {
    fn check_if_admin_account(&self, acct: &Address) -> bool;
}

/// The values the API methods read from the Go `ctx`: the private state identifier of the
/// request and the pre-authenticated token of a multitenant node.
#[derive(Clone, Default)]
pub struct ExtCtx {
    pub psi: Option<PrivateStateIdentifier>,
    pub token: Option<Arc<PreAuthenticatedToken>>,
}

impl ExtCtx {
    pub fn from_call(c: &CallContext) -> ExtCtx {
        ExtCtx { psi: c.private_state_identifier().cloned(), token: c.preauthenticated_token().cloned() }
    }
}

fn err(s: impl Into<String>) -> ApiError {
    quorum_ethapi::eth_api::err(s)
}

/// Go `PrivateExtensionAPI`.
#[derive(Clone)]
pub struct PrivateExtensionApi {
    privacy_service: Arc<PrivacyService>,
}

/// `txa.PrivateFor = append(txa.PrivateFor, participants...)`
fn append_participants(txa: &mut SendTxArgs, participants: Option<Vec<String>>) {
    if let Some(p) = participants {
        if !p.is_empty() {
            let mut cur = txa.private.private_for.take().unwrap_or_default();
            cur.extend(p);
            txa.private.private_for = Some(cur);
        }
    }
}

impl PrivateExtensionApi {
    /// `NewPrivateExtensionAPI`.
    pub fn new(privacy_service: Arc<PrivacyService>) -> PrivateExtensionApi {
        PrivateExtensionApi { privacy_service }
    }

    fn psm_id(&self, ctx: &ExtCtx) -> Result<PrivateStateIdentifier, ApiError> {
        self.privacy_service.api_backend_helper.psmr().resolve_for_user_context(ctx.psi.as_ref()).map(|p| p.id.clone()).map_err(err)
    }

    /// `ActiveExtensionContracts` returns the list of all currently outstanding extension contracts.
    ///
    /// `None` (JSON `null`, Go's nil slice) when the private state of the request cannot be resolved.
    pub fn active_extension_contracts(&self, ctx: &ExtCtx) -> Option<Vec<ExtensionContract>> {
        let guard = self.privacy_service.psi_contracts.lock().unwrap();
        let psi = self.psm_id(ctx).ok()?;
        Some(guard.get(&psi).map(|m| m.values().cloned().collect()).unwrap_or_default())
    }

    fn check_if_contract_under_extension(&self, ctx: &ExtCtx, to_extend: &Address) -> bool {
        self.active_extension_contracts(ctx).unwrap_or_default().iter().any(|v| v.contract_extended == *to_extend)
    }

    fn check_already_voted(&self, address_to_vote_on: &Address, from: &Address, psi: &PrivateStateIdentifier) -> bool {
        let c = self.privacy_service.management_contract(psi, *address_to_vote_on);
        let opts = CallOpts { pending: true, from: *from, ..Default::default() };
        c.check_if_voted(&opts).unwrap_or(false)
    }

    fn check_if_extension_complete(&self, address_to_vote_on: &Address, from: &Address, psi: &PrivateStateIdentifier) -> Result<bool, ApiError> {
        let c = self.privacy_service.management_contract(psi, *address_to_vote_on);
        let opts = CallOpts { pending: true, from: *from, ..Default::default() };
        c.check_if_extension_finished(&opts).map_err(|e| err(e.to_string()))
    }

    fn check_if_public_contract(&self, to_extend: &Address) -> Result<bool, ApiError> {
        let chain = self.privacy_service.state_fetcher.chain_accessor();
        let root = chain.current_block().root();
        let (public, _) = chain.state_at_psi(&root, &PrivateStateIdentifier::default_psi()).map_err(err)?;
        Ok(public.exist(to_extend))
    }

    fn check_if_private_state_exists(&self, psi: &PrivateStateIdentifier, to_extend: &Address) -> Result<bool, ApiError> {
        let chain = self.privacy_service.state_fetcher.chain_accessor();
        let root = chain.current_block().root();
        let (_, private) = chain.state_at_psi(&root, psi).map_err(err)?;
        Ok(!private.get_code(to_extend).is_empty())
    }

    fn do_multi_tenant_checks(&self, ctx: &ExtCtx, address: &Address, txa: &SendTxArgs) -> Result<(), ApiError> {
        let helper = &self.privacy_service.api_backend_helper;
        // SupportsMultitenancy: a token and a multitenant node
        if let (Some(token), true) = (ctx.token.as_ref(), helper.multi_tenant_enabled()) {
            let psm = helper.psmr().resolve_for_user_context(ctx.psi.as_ref()).map_err(err)?;
            let eoa = PrivateStateSecurityAttribute::default().with_psi(psm.id.clone()).with_node_eoa(*address);
            let psm = helper.psmr().resolve_for_managed_party(&txa.private.private_from).map_err(err)?;
            let private_from = PrivateStateSecurityAttribute::default().with_psi(psm.id.clone()).with_node_eoa(*address);
            if !is_authorized(token, &[&eoa, &private_from]).unwrap_or(false) {
                return Err(err(ERR_NOT_AUTHORIZED));
            }
        }
        Ok(())
    }

    fn is_admin(&self, a: &Address) -> bool {
        self.privacy_service.admin_checker.as_ref().map_or(true, |c| c.check_if_admin_account(a))
    }

    fn current_block_hash(&self) -> Hash {
        self.privacy_service.state_fetcher.get_current_block_hash()
    }

    /// `GenerateExtensionApprovalUuid` generates a uuid to be used for contract state extension
    /// approval when calling doVote within the management contract, allowing the approval method
    /// to be called with an external signer.
    pub fn generate_extension_approval_uuid(&self, ctx: &ExtCtx, address_to_vote_on: Address, external_signer_address: Address, mut txa: SendTxArgs) -> Result<String, ApiError> {
        self.do_multi_tenant_checks(ctx, &txa.from, &txa)?;
        let psi = self.psm_id(ctx)?;

        // check if the extension has been completed. if yes no acceptance required
        if self.check_if_extension_complete(&address_to_vote_on, &external_signer_address, &psi)? {
            return Err(err("contract extension process complete. nothing to accept"));
        }

        // get all participants for the contract being extended
        if let Ok(p) = self.privacy_service.get_all_participants(&self.current_block_hash(), &address_to_vote_on, &psi) {
            append_participants(&mut txa, p);
        }

        let voter_list = self.privacy_service.management_contract(&psi, address_to_vote_on).get_all_voters().map_err(|e| err(e.to_string()))?;
        if !check_address_in_list(&external_signer_address, &voter_list) {
            return Err(err(ERR_NOT_ACCEPTOR));
        }
        if self.check_already_voted(&address_to_vote_on, &external_signer_address, &psi) {
            return Err(err("already voted"));
        }
        generate_uuid(&address_to_vote_on, &txa.private.private_from, txa.private.private_for.as_deref().unwrap_or(&[]), &*self.privacy_service.ptm).map_err(err)
    }

    /// `ApproveExtension` submits the vote to the specified extension management contract. The
    /// vote indicates whether to extend a given contract to a new participant or not.
    pub fn approve_extension(&self, ctx: &ExtCtx, address_to_vote_on: Address, vote: bool, mut txa: SendTxArgs) -> Result<String, ApiError> {
        self.do_multi_tenant_checks(ctx, &txa.from, &txa)?;
        let psi = self.psm_id(ctx)?;

        // check if the extension has been completed. if yes no acceptance required
        if self.check_if_extension_complete(&address_to_vote_on, &txa.from, &psi)? {
            return Err(err("contract extension process complete. nothing to accept"));
        }
        if !self.is_admin(&txa.from) {
            return Err(err("account cannot accept extension"));
        }

        if let Ok(p) = self.privacy_service.get_all_participants(&self.current_block_hash(), &address_to_vote_on, &psi) {
            append_participants(&mut txa, p);
        }

        let mut tx_args = self.privacy_service.generate_transact_options(&txa).map_err(err)?;

        let management = self.privacy_service.management_contract(&psi, address_to_vote_on);
        let voter_list = management.get_all_voters().map_err(|e| err(e.to_string()))?;
        let from = tx_args.from;
        if !check_address_in_list(&from, &voter_list) {
            return Err(err(ERR_NOT_ACCEPTOR));
        }
        if self.check_already_voted(&address_to_vote_on, &from, &psi) {
            return Err(err("already voted"));
        }
        let uuid = generate_uuid(&address_to_vote_on, &tx_args.private_from, tx_args.private_for.as_deref().unwrap_or(&[]), &*self.privacy_service.ptm).map_err(err)?;

        // Perform the vote transaction.
        let tx = management.do_vote(&mut tx_args, vote, &uuid).map_err(|e| err(e.to_string()))?;
        Ok(format!("0x{}", hex::encode(tx.hash().0)))
    }

    /// `ExtendContract` deploys a new extension management contract to the blockchain to start
    /// the process of extending a contract to a new participant.
    pub fn extend_contract(&self, ctx: &ExtCtx, to_extend: Address, new_recipient_ptm_public_key: String, recipient_addr: Address, mut txa: SendTxArgs) -> Result<String, ApiError> {
        // check if the contract to be extended is already under extension
        if self.check_if_contract_under_extension(ctx, &to_extend) {
            return Err(err("contract extension in progress for the given contract address"));
        }
        // check if a public contract is being extended
        if self.check_if_public_contract(&to_extend)? {
            return Err(err("extending a public contract!!! not allowed"));
        }
        self.do_multi_tenant_checks(ctx, &txa.from, &txa)?;

        // check if recipient address is 0x0
        if recipient_addr == Address::default() {
            return Err(err("invalid recipient address"));
        }
        let psi = self.psm_id(ctx)?;

        // check if a private contract exists
        if !self.check_if_private_state_exists(&psi, &to_extend)? {
            return Err(err("extending a non-existent private contract!!! not allowed"));
        }
        // check if contract creator
        if !self.privacy_service.check_if_contract_creator(&self.current_block_hash(), &to_extend, &psi) {
            return Err(err("operation not allowed"));
        }

        // if running in permissioned mode with new permissions model ensure that the account
        // extending the contract is an admin account and recipient account is an admin account as well
        if txa.from == recipient_addr {
            return Err(err("account accepting the extension cannot be the account initiating extension"));
        }
        if !self.is_admin(&txa.from) {
            return Err(err("account not an org admin account, cannot initiate extension"));
        }
        if !self.is_admin(&recipient_addr) {
            return Err(err("recipient account address is not an org admin account. cannot accept extension"));
        }

        // check the new key is valid
        if quorum_common::base64::decode_std(new_recipient_ptm_public_key.as_bytes()).is_err() {
            return Err(err("invalid new recipient transaction manager key provided"));
        }

        // check the the intended new recipient will actually receive the extension request
        let n = txa.private.private_for.as_ref().map_or(0, |p| p.len());
        match n {
            0 => {
                let mut v = txa.private.private_for.take().unwrap_or_default();
                v.push(new_recipient_ptm_public_key.clone());
                txa.private.private_for = Some(v);
            }
            1 => {
                if txa.private.private_for.as_ref().unwrap()[0] != new_recipient_ptm_public_key {
                    return Err(err("mismatch between recipient transaction manager key and privateFor argument"));
                }
            }
            _ => return Err(err("invalid transaction manager keys given in privateFor argument")),
        }

        // get all participants for the contract being extended
        if let Ok(p) = self.privacy_service.get_all_participants(&self.current_block_hash(), &to_extend, &psi) {
            append_participants(&mut txa, p);
        }

        // generate some valid transaction options for sending in the transaction
        let mut tx_args = self.privacy_service.generate_transact_options(&txa).map_err(err)?;

        // Deploy the contract
                let (_, tx) = crate::contract::ContractExtender::deploy(&mut tx_args, self.privacy_service.backend(&psi), to_extend, recipient_addr, &new_recipient_ptm_public_key).map_err(|e| err(e.to_string()))?;
        // Return the transaction hash for later lookup
        Ok(format!("0x{}", hex::encode(tx.hash().0)))
    }

    /// `CancelExtension` allows the creator to cancel the given extension contract, ensuring that
    /// no more calls for votes or accepting can be made.
    pub fn cancel_extension(&self, ctx: &ExtCtx, extension_contract: Address, mut txa: SendTxArgs) -> Result<String, ApiError> {
        self.do_multi_tenant_checks(ctx, &txa.from, &txa)?;
        let psi = self.psm_id(ctx)?;

        if self.check_if_extension_complete(&extension_contract, &txa.from, &psi)? {
            return Err(err("contract extension process complete. nothing to cancel"));
        }
        if let Ok(p) = self.privacy_service.get_all_participants(&self.current_block_hash(), &extension_contract, &psi) {
            append_participants(&mut txa, p);
        }

        let mut tx_args = self.privacy_service.generate_transact_options(&txa).map_err(err)?;

        let management = self.privacy_service.management_contract(&psi, extension_contract);
        let creator_address = management.creator(&CallOpts::default()).map_err(|e| err(e.to_string()))?;
        if !check_address_in_list(&tx_args.from, &[creator_address]) {
            return Err(err(ERR_NOT_CREATOR));
        }
        let tx = management.finish(&mut tx_args).map_err(|e| err(e.to_string()))?;
        Ok(format!("0x{}", hex::encode(tx.hash().0)))
    }

    /// `GetExtensionStatus` returns the extension status from the management contract.
    pub fn get_extension_status(&self, ctx: &ExtCtx, extension_contract: Address) -> Result<String, ApiError> {
        let psi = self.psm_id(ctx)?;
        if self.check_if_extension_complete(&extension_contract, &Address::default(), &psi)? {
            return Ok(EXTENSION_COMPLETED.to_string());
        }
        Ok(EXTENSION_IN_PROGRESS.to_string())
    }

    /// The RPC service (`quorumExtension_*`): when the node is a QLight client with a proxy, all
    /// but `activeExtensionContracts` and `getExtensionStatus` are forwarded to the server
    /// (`NewPrivateExtensionProxyAPI`).
    pub fn service(&self) -> Service {
        let proxy = self.privacy_service.api_backend_helper.proxy_client();
        let mut s = Service::named("*extension.PrivateExtensionAPI");
        {
            let a = self.clone();
            s = s.method_ctx("activeExtensionContracts", move |c: CallContext| Ok::<_, ApiError>(a.active_extension_contracts(&ExtCtx::from_call(&c))));
        }
        {
            let a = self.clone();
            s = s.method_ctx("getExtensionStatus", move |c: CallContext, ec: Address| a.get_extension_status(&ExtCtx::from_call(&c), ec));
        }
        match proxy {
            Some(p) => forwarded(s, p),
            None => {
                let a = self.clone();
                s = s.method_ctx("generateExtensionApprovalUuid", move |c: CallContext, v: Address, e: Address, t: SendTxArgs| a.generate_extension_approval_uuid(&ExtCtx::from_call(&c), v, e, t));
                let a = self.clone();
                s = s.method_ctx("approveExtension", move |c: CallContext, v: Address, vote: bool, t: SendTxArgs| a.approve_extension(&ExtCtx::from_call(&c), v, vote, t));
                let a = self.clone();
                s = s.method_ctx("extendContract", move |c: CallContext, te: Address, k: String, r: Address, t: SendTxArgs| a.extend_contract(&ExtCtx::from_call(&c), te, k, r, t));
                let a = self.clone();
                s = s.method_ctx("cancelExtension", move |c: CallContext, e: Address, t: SendTxArgs| a.cancel_extension(&ExtCtx::from_call(&c), e, t));
                s
            }
        }
    }
}

fn forward(p: &Arc<dyn ProxyClient>, method: &str, args: Vec<serde_json::Value>) -> Result<String, ApiError> {
    log::info!("QLight - proxy enabled");
    let v = p.call(method, args)?;
    serde_json::from_value(v).map_err(|e| err(e.to_string()))
}

/// `PrivateExtensionProxyAPI`
fn forwarded(s: Service, p: Arc<dyn ProxyClient>) -> Service {
    // `common.Address.MarshalText`: lowercase hex
    let j = |a: &Address| serde_json::to_value(a.to_hex()).unwrap();
    let t = |a: &SendTxArgs| serde_json::to_value(a).unwrap();
    let (p1, p2, p3, p4) = (p.clone(), p.clone(), p.clone(), p);
    s.method_ctx("generateExtensionApprovalUuid", move |_c: CallContext, v: Address, e: Address, x: SendTxArgs| forward(&p1, "quorumExtension_generateExtensionApprovalUuid", vec![j(&v), j(&e), t(&x)]))
        .method_ctx("approveExtension", move |_c: CallContext, v: Address, vote: bool, x: SendTxArgs| forward(&p2, "quorumExtension_approveExtension", vec![j(&v), serde_json::Value::Bool(vote), t(&x)]))
        .method_ctx("extendContract", move |_c: CallContext, te: Address, k: String, r: Address, x: SendTxArgs| forward(&p3, "quorumExtension_extendContract", vec![j(&te), serde_json::Value::String(k), j(&r), t(&x)]))
        .method_ctx("cancelExtension", move |_c: CallContext, e: Address, x: SendTxArgs| forward(&p4, "quorumExtension_cancelExtension", vec![j(&e), t(&x)]))
}
