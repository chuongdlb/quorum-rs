//! Port of `tests/difficulty_test_util.go`; the difficulty calculators are the ones of
//! `consensus/ethash` (`quorum-consensus`).

use crate::state_test_util::{field, hex_or_dec256, hex_or_dec64, str_of};
use quorum_common::math::num_bigint::BigInt;
use quorum_common::math::u256_to_bigint;
use quorum_common::{Hash, U256};
use quorum_types::Header;
use quorum_params::ChainConfig;
use serde_json::Value;

/// `ethash.CalcDifficulty` over the parent described by the test (the code lives in
/// `quorum_consensus::ethash`).
pub fn calc_difficulty(config: &ChainConfig, time: u64, parent_number: &BigInt, parent_diff: &BigInt, parent_time: u64, uncle_hash: &Hash) -> BigInt {
    // header numbers and difficulties are 256-bit; a parent number of -1 (block 0) wraps like
    // the unsigned fields of the header
    let number = quorum_common::math::bigint_to_u256(parent_number).unwrap_or(U256::MAX);
    let parent = Header { number, difficulty: quorum_common::math::bigint_to_u256(parent_diff).unwrap_or_default(), time: parent_time, uncle_hash: *uncle_hash, ..Default::default() };
    quorum_consensus::ethash::calc_difficulty_big(config, time, &parent)
}

/// A decoded `DifficultyTest`.
pub struct DifficultyTest {
    pub parent_timestamp: u64,
    pub parent_difficulty: BigInt,
    pub uncle_hash: Hash,
    pub current_timestamp: u64,
    pub current_block_number: u64,
    pub current_difficulty: BigInt,
}

impl DifficultyTest {
    pub fn from_value(v: &Value) -> Result<DifficultyTest, String> {
        let o = v.as_object().ok_or("json: cannot unmarshal non-object into tests.DifficultyTest")?;
        let u64f = |n: &str| -> Result<u64, String> { field(o, n).map_or(Ok(0), |v| hex_or_dec64(v, "math.HexOrDecimal64")) };
        let bigf = |n: &str| -> Result<BigInt, String> { field(o, n).map_or(Ok(BigInt::from(0)), |v| hex_or_dec256(v, "math.HexOrDecimal256").map(u256_to_bigint)) };
        let uncle_hash = match field(o, "parentUncles") {
            None => Hash::ZERO,
            Some(v) => Hash::unmarshal_text(str_of(v, "common.Hash")?.as_bytes()).map_err(|e| e.to_string())?,
        };
        Ok(DifficultyTest {
            parent_timestamp: u64f("parentTimestamp")?,
            parent_difficulty: bigf("parentDifficulty")?,
            uncle_hash,
            current_timestamp: u64f("currentTimestamp")?,
            current_block_number: u64f("currentBlockNumber")?,
            current_difficulty: bigf("currentDifficulty")?,
        })
    }

    /// `(*DifficultyTest).Run`
    pub fn run(&self, config: &ChainConfig) -> Result<(), String> {
        let parent_number = BigInt::from(self.current_block_number.wrapping_sub(1) as i64);
        let actual = calc_difficulty(config, self.current_timestamp, &parent_number, &self.parent_difficulty, self.parent_timestamp, &self.uncle_hash);
        if actual != self.current_difficulty {
            return Err(format!(
                "parent[time {} diff {} unclehash:{}] child[time {} number {}] diff {} != expected {}",
                self.parent_timestamp,
                self.parent_difficulty,
                hex::encode(self.uncle_hash.0),
                self.current_timestamp,
                self.current_block_number,
                actual,
                self.current_difficulty
            ));
        }
        Ok(())
    }
}

/// The `tests/difficulty_test.go` table: `(name pattern, config)`, first match wins; no match
/// is the empty config.
pub fn config_table() -> Vec<(regex::Regex, ChainConfig)> {
    use quorum_common::U256;
    let b = |n: u64| Some(U256::from(n));
    let mainnet = ChainConfig {
        chain_id: b(1),
        homestead_block: b(1_150_000),
        dao_fork_block: b(1_920_000),
        dao_fork_support: true,
        eip150_block: b(2_463_000),
        eip150_hash: Hash::from_hex("0x2086799aeebeae135c246c65021c82b4e15a2c451340993aacfd2751886514f0"),
        eip155_block: b(2_675_000),
        eip158_block: b(2_675_000),
        byzantium_block: b(4_370_000),
        ..Default::default()
    };
    let r = |p: &str| regex::Regex::new(p).unwrap();
    let ropsten = (*quorum_params::ROPSTEN_CHAIN_CONFIG).clone();
    vec![
        (r("Ropsten"), ropsten.clone()),
        (r("Morden"), ropsten.clone()),
        (r("Frontier"), ChainConfig::default()),
        (r("Homestead"), ChainConfig { homestead_block: b(0), ..Default::default() }),
        (r("Byzantium"), ChainConfig { byzantium_block: b(0), ..Default::default() }),
        (r("Frontier"), ropsten),
        (r("MainNetwork"), mainnet.clone()),
        (r("CustomMainNetwork"), mainnet.clone()),
        (r("Constantinople"), ChainConfig { constantinople_block: b(0), ..Default::default() }),
        (r("EIP2384"), ChainConfig { muir_glacier_block: b(0), ..Default::default() }),
        (r("difficulty.json"), mainnet),
    ]
}
