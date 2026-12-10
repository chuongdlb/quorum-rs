//! Port of `consensus/istanbul/config.go`: the engine `Config` with its transition lookups.

use std::sync::Arc;

use quorum_common::{Address, U256};
use quorum_params::{Transition, BLOCK_HEADER_MODE, QBFT};

use crate::validator::ProposerPolicy;

/// Go's `bind.ContractCaller` as far as the validator contract binding needs it: a read-only
/// `eth_call` against the state of an (optional) block number.
pub trait ContractCaller: Send + Sync {
    /// `CallContract` (a `nil` block number means the latest state).
    fn call_contract(&self, to: &Address, input: &[u8], block_number: Option<U256>) -> Result<Vec<u8>, String>;
}

/// Go `istanbul.Config`.
#[derive(Clone)]
pub struct Config {
    /// The timeout for each Istanbul round in milliseconds.
    pub request_timeout: u64,
    /// Default minimum difference between two consecutive block's timestamps in second.
    pub block_period: u64,
    /// Default minimum difference between a block and empty block's timestamps in second.
    pub empty_block_period: u64,
    /// The policy for proposer selection.
    pub proposer_policy: Arc<ProposerPolicy>,
    /// The number of blocks after which to checkpoint and reset the pending votes.
    pub epoch: u64,
    /// Number of confirmations required to move from one state to next [2F + 1 to Ceil(2N/3)].
    pub ceil2_nby3_block: Option<U256>,
    /// Max time (in seconds) from current time allowed for blocks, before they're considered
    /// future blocks.
    pub allowed_future_block_time: u64,
    /// Fork block at which block confirmations are done using qbft consensus instead of ibft.
    pub test_qbft_block: Option<U256>,
    /// Mode for setting the beneficiary, either: list, besu, validators.
    pub beneficiary_mode: Option<String>,
    /// Reward.
    pub block_reward: Option<U256>,
    /// Wallet address that benefits at every new block (besu mode).
    pub mining_beneficiary: Option<Address>,
    pub validator_contract: Address,
    pub validators: Vec<Address>,
    pub validator_selection_mode: Option<String>,
    pub client: Option<Arc<dyn ContractCaller>>,
    pub max_request_timeout_seconds: u64,
    pub transitions: Vec<Transition>,
}

impl Default for Config {
    /// Go `DefaultConfig`.
    fn default() -> Config {
        Config {
            request_timeout: 10000,
            block_period: 5,
            empty_block_period: 0,
            proposer_policy: ProposerPolicy::new_round_robin(),
            epoch: 30000,
            ceil2_nby3_block: Some(U256::ZERO),
            allowed_future_block_time: 0,
            test_qbft_block: Some(U256::ZERO),
            beneficiary_mode: None,
            block_reward: None,
            mining_beneficiary: None,
            validator_contract: Address::default(),
            validators: Vec::new(),
            validator_selection_mode: None,
            client: None,
            max_request_timeout_seconds: 0,
            transitions: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Config{{epoch: {}, blockPeriod: {}, requestTimeout: {}}}", self.epoch, self.block_period, self.request_timeout)
    }
}

impl Config {
    /// Go `QBFTBlockNumber`: -1 when no test fork block is configured.
    pub fn qbft_block_number(&self) -> i64 {
        match &self.test_qbft_block {
            None => -1,
            Some(b) => b.as_limbs()[0] as i64,
        }
    }

    /// Go `IsQBFTConsensusAt` (the Go function treats a nil block number as 0 only after the
    /// test-fork comparison, which would dereference it; `None` here is block 0).
    pub fn is_qbft_consensus_at(&self, block_number: Option<&U256>) -> bool {
        if let Some(t) = &self.test_qbft_block {
            if *t == U256::ZERO {
                return true;
            }
            if let Some(n) = block_number {
                if n >= t {
                    return true;
                }
            }
        }
        let n = block_number.copied().unwrap_or(U256::ZERO);
        let mut result = false;
        self.get_transition_value(Some(&n), |t| {
            if t.algorithm.eq_ignore_ascii_case(QBFT) {
                result = true;
            }
        });
        result
    }

    /// Go `GetConfig`: the configuration with every transition up to `block_number` applied.
    pub fn get_config(&self, block_number: &U256) -> Config {
        self.get_config_opt(Some(block_number))
    }

    /// `GetConfig` with a possibly nil block number (no transition applies then).
    pub fn get_config_opt(&self, block_number: Option<&U256>) -> Config {
        let mut new_config = self.clone();
        self.get_transition_value(block_number, |t| {
            if t.request_timeout_seconds != 0 {
                new_config.request_timeout = t.request_timeout_seconds.wrapping_mul(1000);
            }
            if t.epoch_length != 0 {
                new_config.epoch = t.epoch_length;
            }
            if t.block_period_seconds != 0 {
                new_config.block_period = t.block_period_seconds;
            }
            if let Some(e) = t.empty_block_period_seconds {
                new_config.empty_block_period = e;
            }
            if let Some(m) = &t.beneficiary_mode {
                new_config.beneficiary_mode = Some(m.clone());
            }
            if let Some(r) = &t.block_reward {
                new_config.block_reward = Some(r.0);
            }
            if let Some(m) = &t.mining_beneficiary {
                new_config.mining_beneficiary = Some(*m);
            }
            if !t.validator_selection_mode.is_empty() {
                new_config.validator_selection_mode = Some(t.validator_selection_mode.clone());
            }
            if t.validator_contract_address != Address::default() {
                new_config.validator_contract = t.validator_contract_address;
            }
            if let Some(v) = &t.validators {
                if !v.is_empty() {
                    new_config.validators = v.clone();
                }
            }
            if let Some(m) = t.max_request_timeout_seconds {
                new_config.max_request_timeout_seconds = m;
            }
        });
        new_config
    }

    /// Go `GetValidatorContractAddress`.
    pub fn get_validator_contract_address(&self, block_number: &U256) -> Address {
        let mut addr = self.validator_contract;
        self.get_transition_value(Some(block_number), |t| {
            if t.validator_contract_address != Address::default() {
                addr = t.validator_contract_address;
            }
        });
        addr
    }

    /// Go `GetValidatorSelectionMode`.
    pub fn get_validator_selection_mode(&self, block_number: &U256) -> String {
        let mut mode = match &self.validator_selection_mode {
            Some(m) => m.clone(),
            None => BLOCK_HEADER_MODE.to_string(),
        };
        self.get_transition_value(Some(block_number), |t| {
            if !t.validator_selection_mode.is_empty() {
                mode = t.validator_selection_mode.clone();
            }
        });
        mode
    }

    /// Go `GetValidatorsAt`: the configured validators at block 0, or the validators of the
    /// *first* transition when it starts exactly at `block_number` (Go's loop returns on its first
    /// iteration).
    pub fn get_validators_at(&self, block_number: &U256) -> Vec<Address> {
        if *block_number == U256::ZERO && !self.validators.is_empty() {
            return self.validators.clone();
        }
        if let Some(t) = self.transitions.first() {
            if t.block.unwrap_or(U256::ZERO) == *block_number {
                return t.validators.clone().unwrap_or_default();
            }
        }
        Vec::new()
    }

    /// Go `Get2FPlus1Enabled`.
    pub fn get_2f_plus_1_enabled(&self, block_number: &U256) -> bool {
        let mut enabled = false;
        self.get_transition_value(Some(block_number), |t| {
            if let Some(b) = &t.two_f_plus_one_enabled {
                enabled = **b;
            }
        });
        enabled
    }

    /// Go `getTransitionValue`.
    pub fn get_transition_value<F: FnMut(&Transition)>(&self, num: Option<&U256>, mut callback: F) {
        if let Some(num) = num {
            for t in &self.transitions {
                if t.block.unwrap_or(U256::ZERO) > *num {
                    break;
                }
                callback(t);
            }
        }
    }
}

/// Go `ProposerPolicy.MarshalTOML`: the policy as the TOML string `id = <n>\n` (it is embedded as a
/// string value of the node's TOML config).
pub fn proposer_policy_to_toml(id: u64) -> String {
    format!("id = {id}\n")
}

/// Go `ProposerPolicy.UnmarshalTOML`: parses the `id = <n>` document.
pub fn proposer_policy_id_from_toml(doc: &str) -> Result<u64, String> {
    for line in doc.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case("id") {
                return v.trim().parse::<u64>().map_err(|e| e.to_string());
            }
        }
    }
    Ok(0)
}

fn set_bft_config(c: &mut Config, bft: &quorum_params::BFTConfig) {
    if bft.block_period_seconds != 0 {
        c.block_period = bft.block_period_seconds;
    }
    if let Some(e) = bft.empty_block_period_seconds {
        c.empty_block_period = e;
    }
    if bft.request_timeout_seconds != 0 {
        c.request_timeout = bft.request_timeout_seconds.wrapping_mul(1000);
    }
    if bft.epoch_length != 0 {
        c.epoch = bft.epoch_length;
    }
    if bft.proposer_policy != 0 {
        c.proposer_policy = ProposerPolicy::new(bft.proposer_policy);
    }
    if bft.ceil2_nby3_block.is_some() {
        c.ceil2_nby3_block = bft.ceil2_nby3_block;
    }
}

/// The istanbul half of Go `eth/ethconfig.CreateConsensusEngine`: the engine `Config` for a
/// chain configuration, or `None` when the chain does not use IBFT/QBFT (clique has to be
/// checked by the caller first, like Go does).
///
/// Go also stores the IBFT/QBFT section it derives from the transitions back into the shared
/// chain config; this function does not write to the chain config.
pub fn from_chain_config(chain_config: &quorum_params::ChainConfig, allowed_future_block_time: u64) -> Option<Config> {
    use quorum_params::{BFTConfig, IBFT};
    let mut config = Config::default();
    if !chain_config.transitions.is_empty() {
        config.transitions = chain_config.transitions.clone();
    }
    // If Istanbul is requested, set it up
    if let Some(ist) = &chain_config.istanbul {
        if ist.epoch != 0 {
            config.epoch = ist.epoch;
        }
        config.proposer_policy = ProposerPolicy::new(ist.proposer_policy);
        config.ceil2_nby3_block = ist.ceil2_nby3_block;
        config.allowed_future_block_time = allowed_future_block_time;
        config.test_qbft_block = ist.test_qbft_block;
        return Some(config);
    }
    let from_transitions = |algorithm: &str| -> Option<BFTConfig> {
        let mut found = None;
        chain_config.get_transition_value(&U256::ZERO, |t| {
            if t.algorithm.eq_ignore_ascii_case(algorithm) {
                found = Some(BFTConfig {
                    epoch_length: t.epoch_length,
                    block_period_seconds: t.block_period_seconds,
                    empty_block_period_seconds: t.empty_block_period_seconds,
                    validator_contract_address: t.validator_contract_address,
                    request_timeout_seconds: t.request_timeout_seconds,
                    ..BFTConfig::ZERO
                });
            }
        });
        found
    };
    let ibft_bft: Option<BFTConfig> = match &chain_config.ibft {
        Some(i) => Some(i.bft().clone()),
        None if !chain_config.transitions.is_empty() => from_transitions(IBFT),
        None => None,
    };
    if let Some(bft) = ibft_bft {
        set_bft_config(&mut config, &bft);
        config.test_qbft_block = None;
        if bft.validator_contract_address != Address::default() {
            config.validator_contract = bft.validator_contract_address;
        }
        return Some(config);
    }
    let qbft: Option<quorum_params::QBFTConfig> = match &chain_config.qbft {
        Some(q) => Some(q.clone()),
        None if !chain_config.transitions.is_empty() => {
            from_transitions(QBFT).map(|bft| quorum_params::QBFTConfig { bft: Some(bft), ..Default::default() })
        }
        None => None,
    };
    if let Some(q) = qbft {
        let bft = q.bft().clone();
        set_bft_config(&mut config, &bft);
        config.test_qbft_block = Some(U256::ZERO);
        if bft.validator_contract_address != Address::default() {
            config.validator_contract = bft.validator_contract_address;
        }
        config.block_reward = q.block_reward.as_ref().map(|r| r.0);
        config.beneficiary_mode = q.beneficiary_mode.clone();
        config.mining_beneficiary = q.mining_beneficiary;
        config.validator_selection_mode = q.validator_selection_mode.clone();
        config.validators = q.validators.clone().unwrap_or_default();
        if let Some(m) = q.max_request_timeout_seconds {
            if m > 0 {
                config.max_request_timeout_seconds = m;
            }
        }
        return Some(config);
    }
    None
}
