//! Port of `core/state_transition.go` and `core/state_transition_pmh.go`.
//!
//! The State Transitioning Model
//!
//! A state transition is a change made when a transaction is applied to the current world state
//! The state transitioning model does all the necessary work to work out a valid new state root.
//!
//! 1) Nonce handling
//! 2) Pre pay gas
//! 3) Create a new state object if the recipient is \0*32
//! 4) Value transfer
//! == If contract creation ==
//!   4a) Attempt to run transaction data
//!   4b) If valid, use result as code for the new state object
//! == end ==
//! 5) Run Script section
//! 6) Derive new state root

use crate::error::Error;
use crate::gaspool::GasPool;
use crate::private::{self, ExtraMetadata};
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_params::{
    TX_ACCESS_LIST_ADDRESS_GAS, TX_ACCESS_LIST_STORAGE_KEY_GAS, TX_DATA_NON_ZERO_GAS_EIP2028,
    TX_DATA_NON_ZERO_GAS_FRONTIER, TX_DATA_ZERO_GAS, TX_GAS, TX_GAS_CONTRACT_CREATION,
};
use quorum_types::{AccessList, Message, PrivacyMetadata as TxPrivacyMetadata};
use quorum_vm::contract::AccountRef;
use quorum_vm::contracts::active_precompiles;
use quorum_vm::errors::VmError;
use quorum_vm::evm::{Evm, StateHandle};
use quorum_vm::privacy::PrivacyMetadata as StatePrivacyMetadata;

/// ExecutionResult includes all output after executing given evm message no matter the
/// execution itself is successful or not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExecutionResult {
    /// Total used gas but include the refunded gas
    pub used_gas: u64,
    /// Any encountered error (listed in core/vm/errors.go, or a Quorum core error)
    pub err: Option<Error>,
    /// Returned data from evm(function result or data supplied with revert opcode)
    pub return_data: Vec<u8>,
}

impl ExecutionResult {
    /// Failed returns the indicator whether the execution is successful or not
    pub fn failed(&self) -> bool {
        self.err.is_some()
    }

    /// Return is a helper function to help caller distinguish between revert reason and
    /// function return. Return returns the data after execution if no error occurs.
    pub fn return_(&self) -> Vec<u8> {
        if self.err.is_some() {
            return Vec::new();
        }
        self.return_data.clone()
    }

    /// Revert returns the concrete revert reason if the execution is aborted by `REVERT`
    /// opcode. Note the reason can be nil if no data supplied with revert opcode.
    pub fn revert(&self) -> Option<Vec<u8>> {
        if self.err != Some(Error::Vm(VmError::ExecutionReverted)) {
            return None;
        }
        Some(self.return_data.clone())
    }
}

/// IntrinsicGas computes the 'intrinsic gas' for a message with the given data.
pub fn intrinsic_gas(
    data: &[u8],
    access_list: &AccessList,
    is_contract_creation: bool,
    is_homestead: bool,
    is_eip2028: bool,
) -> Result<u64, Error> {
    // Set the starting gas for the raw transaction
    let mut gas: u64 = if is_contract_creation && is_homestead { TX_GAS_CONTRACT_CREATION } else { TX_GAS };
    // Bump the required gas by the amount of transactional data
    if !data.is_empty() {
        // Zero and non-zero bytes are priced differently
        let nz = data.iter().filter(|b| **b != 0).count() as u64;
        // Make sure we don't exceed uint64 for all data combinations
        let non_zero_gas = if is_eip2028 { TX_DATA_NON_ZERO_GAS_EIP2028 } else { TX_DATA_NON_ZERO_GAS_FRONTIER };
        if (u64::MAX - gas) / non_zero_gas < nz {
            return Err(Error::GasUintOverflow);
        }
        gas += nz * non_zero_gas;

        let z = data.len() as u64 - nz;
        if (u64::MAX - gas) / TX_DATA_ZERO_GAS < z {
            return Err(Error::GasUintOverflow);
        }
        gas += z * TX_DATA_ZERO_GAS;
    }
    gas += access_list.len() as u64 * TX_ACCESS_LIST_ADDRESS_GAS;
    gas += access_list.storage_keys() as u64 * TX_ACCESS_LIST_STORAGE_KEY_GAS;
    Ok(gas)
}

/// StateTransition. See the module doc.
pub struct StateTransition<'a> {
    gp: &'a mut GasPool,
    msg: &'a Message,
    gas: u64,
    gas_price: U256,
    initial_gas: u64,
    value: U256,
    data: Vec<u8>,
    state: StateHandle,
    evm: &'a mut Evm,
}

/// ApplyMessage computes the new state by applying the given message against the old state
/// within the environment.
///
/// ApplyMessage returns the bytes returned by any EVM execution (if it took place), the gas
/// used (which includes gas refunds) and an error if it failed. An error always indicates a
/// core error meaning that the message would always fail for that particular state and would
/// never be accepted within a block.
pub fn apply_message(evm: &mut Evm, msg: &Message, gp: &mut GasPool) -> Result<ExecutionResult, Error> {
    StateTransition::new(evm, msg, gp).transition_db()
}

impl<'a> StateTransition<'a> {
    /// NewStateTransition initialises and returns a new state transition object.
    pub fn new(evm: &'a mut Evm, msg: &'a Message, gp: &'a mut GasPool) -> StateTransition<'a> {
        StateTransition {
            gp,
            gas: 0,
            gas_price: msg.gas_price(),
            initial_gas: 0,
            value: msg.value(),
            data: msg.data().to_vec(),
            state: evm.public_state().clone(),
            msg,
            evm,
        }
    }

    /// to returns the recipient of the message.
    fn to(&self) -> Address {
        match self.msg.to() {
            None => Address::ZERO, /* contract creation */
            Some(a) => a,
        }
    }

    fn buy_gas(&mut self) -> Result<(), Error> {
        let mgval = U256::from(self.msg.gas()).wrapping_mul(self.gas_price);
        let have = self.state.get_balance(&self.msg.from());
        if have < mgval {
            return Err(Error::wrap(
                Error::InsufficientFunds,
                format!("address {} have {} want {}", self.msg.from().hex(), have, mgval),
            ));
        }
        self.gp.sub_gas(self.msg.gas())?;
        self.gas += self.msg.gas();

        self.initial_gas = self.msg.gas();
        self.state.sub_balance(&self.msg.from(), &mgval);
        Ok(())
    }

    fn pre_check(&mut self) -> Result<(), Error> {
        // Make sure this transaction's nonce is correct.
        if self.msg.check_nonce() {
            let st_nonce = self.state.get_nonce(&self.msg.from());
            let msg_nonce = self.msg.nonce();
            if st_nonce < msg_nonce {
                return Err(Error::wrap(
                    Error::NonceTooHigh,
                    format!("address {}, tx: {} state: {}", self.msg.from().hex(), msg_nonce, st_nonce),
                ));
            } else if st_nonce > msg_nonce {
                return Err(Error::wrap(
                    Error::NonceTooLow,
                    format!("address {}, tx: {} state: {}", self.msg.from().hex(), msg_nonce, st_nonce),
                ));
            }
        }
        self.buy_gas()
    }

    /// TransitionDb will transition the state by applying the current message and returning the
    /// evm execution result with following fields.
    ///
    ///   - used gas: total gas used (including gas being refunded)
    ///   - returndata: the returned data from evm
    ///   - concrete execution error: various **EVM** error which aborts the execution,
    ///     e.g. ErrOutOfGas, ErrExecutionReverted
    ///
    /// However if any consensus issue encountered, return the error directly with nil evm
    /// execution result.
    ///
    /// Quorum:
    ///  1. Intrinsic gas is calculated based on the encrypted payload hash and NOT the actual
    ///     private payload.
    ///  2. For private transactions, we only deduct intrinsic gas from the gas pool regardless
    ///     the current node is party to the transaction or not.
    ///  3. For privacy marker transactions, we only deduct the PMT gas from the gas pool. No gas
    ///     is deducted for the internal private transaction, regardless of whether the current
    ///     node is a party.
    ///  4. With multitenancy support, we enforce the party set in the contract index must
    ///     contain all parties from the transaction. This is to detect unauthorized access from
    ///     a legit proxy contract to an unauthorized contract.
    ///
    /// (Where Go returns both a result and a non-nil error the result is never used by callers;
    /// here the error wins.)
    pub fn transition_db(&mut self) -> Result<ExecutionResult, Error> {
        // First check this message satisfies all consensus rules before applying the message.
        // The rules include these clauses
        //
        // 1. the nonce of the message caller is correct
        // 2. caller has enough balance to cover transaction fee(gaslimit * gasprice)
        // 3. the amount of gas required is available in the block
        // 4. the purchased gas is enough to cover intrinsic usage
        // 5. there is no overflow when calculating intrinsic gas
        // 6. caller has enough balance to cover asset transfer for **topmost** call

        // Check clauses 1-3, buy gas if everything is correct
        self.pre_check()?;
        let msg = self.msg;
        let sender = AccountRef(msg.from());
        let block_number = self.evm.context.block_number;
        let homestead = self.evm.chain_config().is_homestead(&block_number);
        let istanbul = self.evm.chain_config().is_istanbul(&block_number);
        let contract_creation = msg.to().is_none();
        let is_quorum = self.evm.chain_config().is_quorum;
        let snapshot = self.evm.state_db.snapshot();

        let data: Vec<u8>;
        let mut is_private = false;
        let public_state = self.state.clone();
        let mut pmh = PrivateMessageHandler::default();
        if is_quorum && msg.is_private() {
            is_private = true;
            pmh.snapshot = snapshot;
            pmh.eph = EncryptedPayloadHash::from_slice(&self.data);
            let received = private::receive(&pmh.eph);
            let (payload, md, err) = match received {
                Ok(r) => (r.data, r.extra_metadata, None),
                Err(e) => (None, None, Some(e)),
            };
            pmh.received_privacy_metadata = md;
            // Increment the public account nonce if:
            // 1. Tx is private and *not* a participant of the group and either call or create
            // 2. Tx is private we are part of the group and is a call
            if err.is_some() || !contract_creation {
                public_state.set_nonce(&sender.0, public_state.get_nonce(&sender.0) + 1);
            }
            if err.is_some() {
                return Ok(ExecutionResult { used_gas: 0, err: None, return_data: Vec::new() });
            }

            pmh.has_private_payload = payload.is_some();
            data = payload.unwrap_or_default();

            let (vm_err, consensus_err) = pmh.prepare(self);
            if consensus_err.is_some() || vm_err.is_some() {
                return match consensus_err {
                    Some(e) => Err(e),
                    None => Ok(ExecutionResult { used_gas: 0, err: vm_err, return_data: Vec::new() }),
                };
            }
        } else {
            data = self.data.clone();
        }

        // Pay intrinsic gas. For a private contract this is done using the public hash passed
        // in, not the private data retrieved above. This is because we need any (participant)
        // validator node to get the same result as a (non-participant) minter node, to avoid
        // out-of-gas issues.
        // Check clauses 4-5, subtract intrinsic gas if everything is correct
        let gas = intrinsic_gas(&self.data, msg.access_list(), contract_creation, homestead, istanbul)?;
        if self.gas < gas {
            return Err(Error::wrap(Error::IntrinsicGas, format!("have {}, want {}", self.gas, gas)));
        }
        self.gas -= gas;

        // Check clause 6
        let value = msg.value();
        if !value.is_zero() && !(self.evm.context.can_transfer)(&*self.state, &msg.from(), &value) {
            return Err(Error::wrap(Error::InsufficientFundsForTransfer, format!("address {}", msg.from().hex())));
        }

        // Set up the initial access list.
        let rules = self.evm.chain_config().rules(&block_number);
        if rules.is_berlin {
            self.state.prepare_access_list(&msg.from(), msg.to().as_ref(), &active_precompiles(&rules), msg.access_list());
        }

        // vm errors do not effect consensus and are therefor not assigned to err, except for
        // insufficient balance error.
        let (ret, leftover_gas, vmerr): (Vec<u8>, u64, Option<VmError>);
        if contract_creation {
            let (r, _, l, e) = self.evm.create(&sender, data, self.gas, &self.value);
            ret = r;
            leftover_gas = l;
            vmerr = e;
        } else {
            // Increment the account nonce only if the transaction isn't private.
            // If the transaction is private it has already been incremented on the public state.
            if !is_private {
                public_state.set_nonce(&msg.from(), public_state.get_nonce(&sender.0) + 1);
            }
            let to = if is_quorum { msg.to().unwrap() } else { self.to() };
            // if input is empty for the smart contract call, return (refunding any gas deducted)
            if data.is_empty() && is_private {
                self.refund_gas();
                let reward = U256::from(self.gas_used()).wrapping_mul(self.gas_price);
                self.state.add_balance(&self.evm.context.coinbase, &reward);
                return Ok(ExecutionResult { used_gas: 0, err: None, return_data: Vec::new() });
            }

            let (r, l, e) = self.evm.call(&sender, to, &data, self.gas, &self.value);
            ret = r;
            leftover_gas = l;
            vmerr = e;
        }
        if let Some(e) = &vmerr {
            // The only possible consensus-error would be if there wasn't sufficient balance to
            // make the transfer happen. The first balance transfer may never fail.
            if *e == VmError::InsufficientBalance {
                return Err(Error::Vm(e.clone()));
            }
            // multitenancy.ErrNotAuthorized
            if e.to_string() == "not authorized" {
                return Err(Error::NotAuthorized);
            }
        }

        // Quorum - Privacy Enhancements
        // perform privacy enhancements checks
        let mut err: Option<Error> = None;
        if pmh.must_verify(self) {
            let (exit_early, e) = pmh.verify(self, vmerr.as_ref());
            err = e;
            if exit_early {
                return match err {
                    Some(e) => Err(e),
                    None => Ok(ExecutionResult {
                        used_gas: 0,
                        err: Some(Error::PrivateContractInteractionVerificationFailed),
                        return_data: Vec::new(),
                    }),
                };
            }
        }
        // End Quorum - Privacy Enhancements

        // Pay gas used during contract creation or execution (st.gas tracks remaining gas)
        // However, if private contract then we don't want to do this else we can get a mismatch
        // between a (non-participant) minter and (participant) validator, which can cause a
        // 'BAD BLOCK' crash.
        if !is_private {
            self.gas = leftover_gas;
        }

        // Quorum with gas enabled we can specify if it goes to coinbase(ie validators) or a
        // fixed beneficiary. Note the rewards here are only for transitions, any additional
        // block rewards must go
        let reward_account = self
            .evm
            .chain_config()
            .get_reward_account(&block_number, &self.evm.context.coinbase)
            .map_err(|e| Error::Other(e.to_string()))?;

        self.refund_gas();
        let reward = U256::from(self.gas_used()).wrapping_mul(self.gas_price);
        self.state.add_balance(&reward_account, &reward);

        if is_private {
            return match err {
                Some(e) => Err(e),
                None => Ok(ExecutionResult { used_gas: 0, err: vmerr.map(Error::Vm), return_data: ret }),
            };
        }
        // End Quorum

        Ok(ExecutionResult { used_gas: self.gas_used(), err: vmerr.map(Error::Vm), return_data: ret })
    }

    fn refund_gas(&mut self) {
        // Quorum
        if self.msg.is_inner_private() {
            // Quorum
            // This is the inner private transaction of a PMT, need to ensure that ALL gas is
            // refunded to prevent a mismatch between a (non-participant) minter and
            // (participant) validator.
            self.gas += self.gas_used();
        } else {
            // run original code
            // Apply refund counter, capped to half of the used gas.
            let mut refund = self.gas_used() / 2;
            if refund > self.state.get_refund() {
                refund = self.state.get_refund();
            }
            self.gas += refund;
        }

        // Return ETH for remaining gas, exchanged at the original rate.
        let remaining = U256::from(self.gas).wrapping_mul(self.gas_price);
        self.state.add_balance(&self.msg.from(), &remaining);

        // Also return remaining gas to the block gas counter so it is available for the next
        // transaction.
        self.gp.add_gas(self.gas);
    }

    /// gasUsed returns the amount of gas used up by the state transition.
    fn gas_used(&self) -> u64 {
        self.initial_gas - self.gas
    }
}

/// `pmcStateTransitionAPI`: what the private message handler needs of the state transition (a
/// trait so that the handler can be tested with a stub).
trait PmcStateTransitionApi {
    fn set_tx_privacy_metadata(&mut self, pm: Option<TxPrivacyMetadata>);
    fn is_privacy_enhancements_enabled(&self) -> bool;
    fn revert_to_snapshot(&self, snapshot: i32);
    fn get_state_privacy_metadata(&self, addr: &Address) -> Result<Option<StatePrivacyMetadata>, String>;
    fn calculate_merkle_root(&self) -> Result<Hash, String>;
    fn affected_contracts(&self) -> Vec<Address>;
}

impl PmcStateTransitionApi for StateTransition<'_> {
    fn set_tx_privacy_metadata(&mut self, pm: Option<TxPrivacyMetadata>) {
        self.evm.set_tx_privacy_metadata(pm)
    }
    fn is_privacy_enhancements_enabled(&self) -> bool {
        self.evm.chain_config().is_privacy_enhancements_enabled(&self.evm.context.block_number)
    }
    fn revert_to_snapshot(&self, snapshot: i32) {
        self.evm.state_db.revert_to_snapshot(snapshot)
    }
    fn get_state_privacy_metadata(&self, addr: &Address) -> Result<Option<StatePrivacyMetadata>, String> {
        self.evm.state_db.get_privacy_metadata(addr).map_err(|e| e.0)
    }
    fn calculate_merkle_root(&self) -> Result<Hash, String> {
        self.evm.calculate_merkle_root().map_err(|e| e.0)
    }
    fn affected_contracts(&self) -> Vec<Address> {
        self.evm.affected_contracts()
    }
}

/// `privateMessageHandler` of `state_transition_pmh.go`.
#[derive(Default)]
struct PrivateMessageHandler {
    has_private_payload: bool,
    snapshot: i32,
    received_privacy_metadata: Option<ExtraMetadata>,
    eph: EncryptedPayloadHash,
}

impl PrivateMessageHandler {
    fn must_verify(&self, st: &dyn PmcStateTransitionApi) -> bool {
        self.has_private_payload && self.received_privacy_metadata.is_some() && st.is_privacy_enhancements_enabled()
    }

    /// checks the privacy metadata in the state transition context
    /// returns vmError if there is an error in the EVM execution
    /// returns consensusErr if there is an error in the consensus execution
    fn prepare(&mut self, st: &mut dyn PmcStateTransitionApi) -> (Option<Error>, Option<Error>) {
        if let Some(md) = &self.received_privacy_metadata {
            if !st.is_privacy_enhancements_enabled() && md.privacy_flag.is_not_standard_private() {
                // This situation is only possible if the current node has been upgraded (both
                // quorum and tessera) yet the node did not apply the privacyEnhancementsBlock
                // configuration (with a network agreed block height). Since this would be
                // considered node misconfiguration the behavior should be changed to return an
                // error which would then cause the node not to apply the block.
                return (
                    Some(Error::PrivacyEnhancedReceivedWhenDisabled),
                    Some(Error::Other(format!(
                        "Privacy enhanced transaction received while privacy enhancements are disabled. Please check your node configuration. EPH={}",
                        self.eph.to_base64()
                    ))),
                );
            }

            if md.privacy_flag == quorum_types::PRIVACY_FLAG_STATE_VALIDATION && quorum_common::empty_hash(&md.ac_merkle_root) {
                return (Some(Error::PrivacyMetadataInvalidMerkleRoot), None);
            }
            let priv_metadata = quorum_types::new_tx_privacy_metadata(md.privacy_flag);
            st.set_tx_privacy_metadata(Some(priv_metadata));
        }
        (None, None)
    }

    /// If the list of affected CA Transactions by the time evm executes is different from the
    /// list of affected contract transactions returned from Tessera an Error should be thrown
    /// and the state should not be updated. This validation is to prevent cases where the list
    /// of affected contract will have changed by the time the evm actually executes transaction
    /// failed = true will make sure receipt is marked as "failure". Return error will crash the
    /// node and only use when that's the case.
    fn verify(&self, st: &mut dyn PmcStateTransitionApi, vmerr: Option<&VmError>) -> (bool, Option<Error>) {
        let md = self.received_privacy_metadata.as_ref().unwrap();
        // convenient function to return error. It has the same signature as the main function
        let return_error = |st: &dyn PmcStateTransitionApi, an_error: Option<String>| -> (bool, Option<Error>) {
            st.revert_to_snapshot(self.snapshot);
            let err = an_error.map(|e| {
                let v = vmerr.map_or("<nil>".to_string(), |v| v.to_string());
                Error::Other(format!("vmerr={}, err={}", v, e))
            });
            (true, err)
        };
        let actual_ac_addresses = st.affected_contracts();
        let privacy_flag = md.privacy_flag;
        for addr in &actual_ac_addresses {
            // GetPrivacyMetadata is invoked on the privateState (as the tx is private) and it returns:
            // 1. public contacts: privacyMetadata = nil, err = nil
            // 2. private contracts of type:
            // 2.1. StandardPrivate:     privacyMetadata = nil, err = "The provided contract does not have privacy metadata"
            // 2.2. PartyProtection/PSV: privacyMetadata = <data>, err = nil
            let actual = st.get_state_privacy_metadata(addr);
            // when privacyMetadata should have been recovered but wasnt (includes non-party)
            // non party will only be caught here if sender provides privacyFlag
            if actual.is_err() && privacy_flag.is_not_standard_private() {
                return return_error(st, None);
            }
            // both public and standard private contracts will be nil and can be skipped in acoth check
            // public contracts - evm error for write, no error for reads
            // standard private - only error if privacyFlag sent with tx or if no flag sent but other affecteds have privacyFlag
            let actual = match actual {
                Ok(Some(a)) => a,
                _ => continue,
            };
            // Check that the affected contracts privacy flag matches the transaction privacy flag.
            // I know that this is also checked by tessera, but it only checks for non standard
            // private transactions.
            if actual.privacy_flag != md.privacy_flag {
                return return_error(st, None);
            }
            // acoth check - case where node isn't privy to one of actual affecteds
            if md.ac_hashes.not_exist(&actual.creation_tx_hash) {
                return return_error(st, None);
            }
        }

        // check the psv merkle root comparison - for both creation and msg calls
        if !quorum_common::empty_hash(&md.ac_merkle_root) {
            let actual_root = match st.calculate_merkle_root() {
                Ok(r) => r,
                Err(e) => return return_error(st, Some(e)),
            };
            if actual_root != md.ac_merkle_root {
                return return_error(st, None);
            }
        }
        (false, None)
    }
}

#[cfg(test)]
#[path = "state_transition_pmh_tests.rs"]
mod state_transition_pmh_tests;
