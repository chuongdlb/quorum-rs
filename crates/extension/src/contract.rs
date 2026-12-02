//! The management contract of a contract extension (`extension/extensionContracts`).
//!
//! Go has a generated binding (`abigen`); here the ABI JSON and the deployment bytecode are
//! data (`data/ContractExtender.abi`, `data/ContractExtender.bin`, copied from the generated
//! `contract_extender.go`, which holds the output of `solc` for `contract_extender.sol`) and
//! the typed methods go through `quorum_accounts::abi::bind::BoundContract`, exactly as the
//! generated code does. [`ContractExtender::calldata_*`] expose the packed call data of every
//! method for the differential vectors.

use std::sync::{Arc, OnceLock};

use num_bigint::BigInt;
use quorum_accounts::abi::bind::{deploy_contract, BindError, BoundContract, CallOpts, ContractBackend, TransactOpts};
use quorum_accounts::abi::{Abi, Value};
use quorum_common::{Address, Hash};
use quorum_types::{Log, Transaction};

/// `ContractExtenderABI`.
pub const CONTRACT_EXTENDER_ABI: &str = include_str!("../data/ContractExtender.abi");
/// `ContractExtenderBin`: the compiled bytecode used for deploying new contracts.
pub const CONTRACT_EXTENDER_BIN: &str = include_str!("../data/ContractExtender.bin");

pub const ALL_NODES_HAVE_ACCEPTED_TOPIC_HASH: &str = "0xf20540914db019dd7c8d05ed165316a58d1583642772ac46f3d0c29b8644bd36";
pub const CAN_PERFORM_STATE_SHARE_TOPIC_HASH: &str = "0xfd46cafaa71d87561071b8095703a7f081265fad232945049f5cf2d2c39b3d28";
pub const EXTENSION_FINISHED_TOPIC_HASH: &str = "0x79c47b570b18a8a814b785800e5fcbf104e067663589cef1bba07756e3c6ede9";
pub const NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH: &str = "0x04576ede6057794ada68966eebc285c98a2726cbc4929ffd1ad9900336728d93";
pub const NEW_VOTE_TOPIC_HASH: &str = "0x225708d30006b0cc86d855ab91047edb5fe9c2e416412f36c18c6e90fe4e461f";
pub const STATE_SHARED_TOPIC_HASH: &str = "0x67a92539f3cbd7c5a9b36c23c0e2beceb27d2e1b3cd8eda02c623689267ae71e";
pub const UPDATE_MEMBERS_TOPIC_HASH: &str = "0x8adc4573f947f9930560525736f61b116be55049125cb63a36887a40f92f3b44";

/// `common.HexToHash(topic)`.
pub fn topic_hash(s: &str) -> Hash {
    Hash::from_hex(s)
}

/// `ContractExtenderParsedABI`.
pub fn parsed_abi() -> &'static Abi {
    static ABI: OnceLock<Abi> = OnceLock::new();
    ABI.get_or_init(|| Abi::from_json(CONTRACT_EXTENDER_ABI.as_bytes()).expect("the contract extender ABI is valid"))
}

/// `common.FromHex(ContractExtenderBin)`.
pub fn bytecode() -> Vec<u8> {
    quorum_common::bytes::from_hex(CONTRACT_EXTENDER_BIN.trim())
}

/// What the extension needs of a `NewContractExtensionContractCreated` event
/// (`ContractExtenderNewContractExtensionContractCreated`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewContractExtensionContractCreated {
    pub to_extend: Address,
    pub recipient_ptm_key: String,
    pub recipient_address: Address,
}

fn err<T: std::fmt::Display>(e: T) -> BindError {
    BindError(e.to_string())
}

fn unpack(name: &str, data: &[u8]) -> Result<Vec<Value>, BindError> {
    parsed_abi().unpack(name, data).map_err(err)
}

/// `UnpackStateSharedLog`: the address of the shared contract, the PTM hash of the state data and
/// the uuid of the approval.
pub fn unpack_state_shared_log(log_data: &[u8]) -> Result<(Address, String, String), BindError> {
    let v = unpack("StateShared", log_data)?;
    match v.as_slice() {
        [Value::Address(a), Value::String(h), Value::String(u)] => Ok((*a, h.clone(), u.clone())),
        other => Err(err(format!("unexpected StateShared arguments {other:?}"))),
    }
}

/// `UnpackNewExtensionCreatedLog`.
pub fn unpack_new_extension_created_log(data: &[u8]) -> Result<NewContractExtensionContractCreated, BindError> {
    let v = unpack("NewContractExtensionContractCreated", data)?;
    match v.as_slice() {
        [Value::Address(a), Value::String(k), Value::Address(r)] => {
            Ok(NewContractExtensionContractCreated { to_extend: *a, recipient_ptm_key: k.clone(), recipient_address: *r })
        }
        other => Err(err(format!("unexpected NewContractExtensionContractCreated arguments {other:?}"))),
    }
}

fn address_of(v: Vec<Value>) -> Result<Address, BindError> {
    match v.as_slice() {
        [Value::Address(a)] => Ok(*a),
        other => Err(err(format!("unexpected address output {other:?}"))),
    }
}

fn bool_of(v: Vec<Value>) -> Result<bool, BindError> {
    match v.as_slice() {
        [Value::Bool(b)] => Ok(*b),
        other => Err(err(format!("unexpected bool output {other:?}"))),
    }
}

fn string_of(v: Vec<Value>) -> Result<String, BindError> {
    match v.as_slice() {
        [Value::String(s)] => Ok(s.clone()),
        other => Err(err(format!("unexpected string output {other:?}"))),
    }
}

/// `ContractExtender` (the caller and transactor halves): a bound management contract.
pub struct ContractExtender {
    contract: BoundContract,
}

impl ContractExtender {
    /// `NewContractExtender(address, backend)`.
    pub fn new(address: Address, backend: Arc<dyn ContractBackend>) -> ContractExtender {
        ContractExtender { contract: BoundContract::new(address, parsed_abi().clone(), Some(backend.clone()), Some(backend.clone()), Some(backend)) }
    }

    /// `DeployContractExtender(auth, backend, contractAddress, recipientAddress, recipientPTMKey)`.
    pub fn deploy(
        auth: &mut TransactOpts,
        backend: Arc<dyn ContractBackend>,
        contract_address: Address,
        recipient_address: Address,
        recipient_ptm_key: &str,
    ) -> Result<(Address, Transaction), BindError> {
        let (addr, tx, _) = deploy_contract(
            auth,
            parsed_abi().clone(),
            &bytecode(),
            backend,
            &[Value::Address(contract_address), Value::Address(recipient_address), Value::String(recipient_ptm_key.to_string())],
        )?;
        Ok((addr, tx))
    }

    /// The bytes `DeployContract` sends: bytecode followed by the packed constructor arguments.
    pub fn deployment_data(contract_address: Address, recipient_address: Address, recipient_ptm_key: &str) -> Result<Vec<u8>, BindError> {
        let mut data = bytecode();
        data.extend(
            parsed_abi()
                .pack("", &[Value::Address(contract_address), Value::Address(recipient_address), Value::String(recipient_ptm_key.to_string())])
                .map_err(err)?,
        );
        Ok(data)
    }

    pub fn address(&self) -> Address {
        self.contract.address()
    }

    // ----- caller -----

    pub fn check_if_extension_finished(&self, opts: &CallOpts) -> Result<bool, BindError> {
        bool_of(self.contract.call(Some(opts), "checkIfExtensionFinished", &[])?)
    }

    pub fn check_if_voted(&self, opts: &CallOpts) -> Result<bool, BindError> {
        bool_of(self.contract.call(Some(opts), "checkIfVoted", &[])?)
    }

    pub fn contract_to_extend(&self, opts: &CallOpts) -> Result<Address, BindError> {
        address_of(self.contract.call(Some(opts), "contractToExtend", &[])?)
    }

    pub fn creator(&self, opts: &CallOpts) -> Result<Address, BindError> {
        address_of(self.contract.call(Some(opts), "creator", &[])?)
    }

    pub fn total_number_of_voters(&self, opts: &CallOpts) -> Result<BigInt, BindError> {
        match self.contract.call(Some(opts), "totalNumberOfVoters", &[])?.as_slice() {
            [Value::Uint(n)] => Ok(n.clone()),
            other => Err(err(format!("unexpected totalNumberOfVoters output {other:?}"))),
        }
    }

    pub fn wallet_addresses_to_vote(&self, opts: &CallOpts, index: i64) -> Result<Address, BindError> {
        address_of(self.contract.call(Some(opts), "walletAddressesToVote", &[Value::Uint(BigInt::from(index))])?)
    }

    /// Go `EthclientManagementContractFacade.GetAllVoters`.
    pub fn get_all_voters(&self) -> Result<Vec<Address>, BindError> {
        let n = self.total_number_of_voters(&CallOpts::default())?;
        let n = i64::try_from(&n).unwrap_or(0);
        let mut voters = Vec::new();
        for i in 0..n {
            voters.push(self.wallet_addresses_to_vote(&CallOpts::default(), i)?);
        }
        Ok(voters)
    }

    pub fn shared_data_hash(&self, opts: &CallOpts) -> Result<String, BindError> {
        string_of(self.contract.call(Some(opts), "sharedDataHash", &[])?)
    }

    // ----- transactor -----

    pub fn do_vote(&self, opts: &mut TransactOpts, vote: bool, nextuuid: &str) -> Result<Transaction, BindError> {
        self.contract.transact_method(opts, "doVote", &[Value::Bool(vote), Value::String(nextuuid.to_string())])
    }

    pub fn finish(&self, opts: &mut TransactOpts) -> Result<Transaction, BindError> {
        self.contract.transact_method(opts, "finish", &[])
    }

    pub fn set_shared_state_hash(&self, opts: &mut TransactOpts, hash: &str) -> Result<Transaction, BindError> {
        self.contract.transact_method(opts, "setSharedStateHash", &[Value::String(hash.to_string())])
    }

    // ----- packed call data (what the transactions carry) -----

    pub fn calldata_do_vote(vote: bool, nextuuid: &str) -> Vec<u8> {
        parsed_abi().pack("doVote", &[Value::Bool(vote), Value::String(nextuuid.to_string())]).expect("doVote")
    }

    pub fn calldata_finish() -> Vec<u8> {
        parsed_abi().pack("finish", &[]).expect("finish")
    }

    pub fn calldata_set_shared_state_hash(hash: &str) -> Vec<u8> {
        parsed_abi().pack("setSharedStateHash", &[Value::String(hash.to_string())]).expect("setSharedStateHash")
    }

    pub fn calldata_wallet_addresses_to_vote(i: i64) -> Vec<u8> {
        parsed_abi().pack("walletAddressesToVote", &[Value::Uint(BigInt::from(i))]).expect("walletAddressesToVote")
    }

    /// The call data of a method without arguments (`creator`, `checkIfVoted`, ...).
    pub fn calldata_no_args(method: &str) -> Vec<u8> {
        parsed_abi().pack(method, &[]).unwrap_or_else(|e| panic!("{method}: {e}"))
    }
}

/// Whether the first topic of a log is `topic`.
pub fn log_has_topic(log: &Log, topic: &str) -> bool {
    log.topics.first().map_or(false, |t| *t == topic_hash(topic))
}
