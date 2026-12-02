//! Port of `tests/difficulty_test_util.go` plus the difficulty calculators of
//! `consensus/ethash/consensus.go` that it exercises (`CalcDifficulty`), so the difficulty
//! tests can run without a consensus crate.

use crate::state_test_util::{field, hex_or_dec256, hex_or_dec64, str_of};
use num_integer::Integer;
use quorum_common::math::num_bigint::BigInt;
use quorum_common::math::u256_to_bigint;
use quorum_common::Hash;
use quorum_params::ChainConfig;
use serde_json::Value;

const MINIMUM_DIFFICULTY: i64 = 131072;
const DIFFICULTY_BOUND_DIVISOR: i64 = 2048;
const DURATION_LIMIT: i64 = 13;
const EXP_DIFF_PERIOD: i64 = 100000;

/// `types.EmptyUncleHash`
fn empty_uncle_hash() -> Hash {
    quorum_types::EMPTY_UNCLE_HASH
}

fn big(i: i64) -> BigInt {
    BigInt::from(i)
}

/// `big.Int.Exp(2, e, nil)`
fn pow2(e: &BigInt) -> BigInt {
    let e: u64 = e.try_into().expect("exponent fits");
    BigInt::from(1) << e
}

fn make_difficulty_calculator(bomb_delay: i64) -> impl Fn(u64, &BigInt, &BigInt, u64, bool) -> BigInt {
    // Note, the calculations below looks at the parent number, which is 1 below the block
    // number. Thus we remove one from the delay given
    let bomb_delay_from_parent = big(bomb_delay - 1);
    move |time, parent_number, parent_diff, parent_time, uncles_empty| {
        // https://github.com/ethereum/EIPs/issues/100.
        // diff = (parent_diff +
        //         (parent_diff / 2048 * max((2 if len(parent.uncles) else 1) - ((timestamp - parent.timestamp) // 9), -99))
        //        ) + 2^(periodCount - 2)
        let mut x = (BigInt::from(time) - BigInt::from(parent_time)).div_floor(&big(9));
        x = if uncles_empty { big(1) - x } else { big(2) - x };
        // max(..., -99)
        if x < big(-99) {
            x = big(-99);
        }
        let y = parent_diff.div_floor(&big(DIFFICULTY_BOUND_DIVISOR));
        let mut x = parent_diff + y * x;

        // minimum difficulty can ever be (before exponential factor)
        if x < big(MINIMUM_DIFFICULTY) {
            x = big(MINIMUM_DIFFICULTY);
        }
        // calculate a fake block number for the ice-age delay
        // Specification: https://eips.ethereum.org/EIPS/eip-1234
        let mut fake_block_number = big(0);
        if *parent_number >= bomb_delay_from_parent {
            fake_block_number = parent_number - &bomb_delay_from_parent;
        }
        // for the exponential factor
        let period_count = fake_block_number.div_floor(&big(EXP_DIFF_PERIOD));

        // the exponential factor, commonly referred to as "the bomb"
        // diff = diff + 2^(periodCount - 2)
        if period_count > big(1) {
            x += pow2(&(period_count - big(2)));
        }
        x
    }
}

fn calc_difficulty_homestead(time: u64, parent_number: &BigInt, parent_diff: &BigInt, parent_time: u64) -> BigInt {
    // https://github.com/ethereum/EIPs/blob/master/EIPS/eip-2.md
    // diff = (parent_diff +
    //         (parent_diff / 2048 * max(1 - (block_timestamp - parent_timestamp) // 10, -99))
    //        ) + 2^(periodCount - 2)
    // 1 - (block_timestamp - parent_timestamp) // 10
    let mut x = big(1) - (BigInt::from(time) - BigInt::from(parent_time)).div_floor(&big(10));
    // max(1 - (block_timestamp - parent_timestamp) // 10, -99)
    if x < big(-99) {
        x = big(-99);
    }
    let y = parent_diff.div_floor(&big(DIFFICULTY_BOUND_DIVISOR));
    let mut x = parent_diff + y * x;

    // minimum difficulty can ever be (before exponential factor)
    if x < big(MINIMUM_DIFFICULTY) {
        x = big(MINIMUM_DIFFICULTY);
    }
    // for the exponential factor
    let period_count = (parent_number + big(1)).div_floor(&big(EXP_DIFF_PERIOD));
    // the exponential factor, commonly referred to as "the bomb"
    if period_count > big(1) {
        x += pow2(&(period_count - big(2)));
    }
    x
}

fn calc_difficulty_frontier(time: u64, parent_number: &BigInt, parent_diff: &BigInt, parent_time: u64) -> BigInt {
    let adjust = parent_diff.div_floor(&big(DIFFICULTY_BOUND_DIVISOR));
    let mut diff = if BigInt::from(time) - BigInt::from(parent_time) < big(DURATION_LIMIT) { parent_diff + adjust } else { parent_diff - adjust };
    if diff < big(MINIMUM_DIFFICULTY) {
        diff = big(MINIMUM_DIFFICULTY);
    }
    let period_count = (parent_number + big(1)).div_floor(&big(EXP_DIFF_PERIOD));
    if period_count > big(1) {
        // diff = diff + 2^(periodCount - 2)
        diff += pow2(&(period_count - big(2)));
        if diff < big(MINIMUM_DIFFICULTY) {
            diff = big(MINIMUM_DIFFICULTY);
        }
    }
    diff
}

/// `ethash.CalcDifficulty`
pub fn calc_difficulty(config: &ChainConfig, time: u64, parent_number: &BigInt, parent_diff: &BigInt, parent_time: u64, uncle_hash: &Hash) -> BigInt {
    let next = quorum_common::math::bigint_to_u256(&(parent_number + big(1))).unwrap_or_default();
    let uncles_empty = *uncle_hash == empty_uncle_hash();
    if config.is_catalyst(&next) {
        big(1)
    } else if config.is_muir_glacier(&next) {
        make_difficulty_calculator(9_000_000)(time, parent_number, parent_diff, parent_time, uncles_empty)
    } else if config.is_constantinople(&next) {
        make_difficulty_calculator(5_000_000)(time, parent_number, parent_diff, parent_time, uncles_empty)
    } else if config.is_byzantium(&next) {
        make_difficulty_calculator(3_000_000)(time, parent_number, parent_diff, parent_time, uncles_empty)
    } else if config.is_homestead(&next) {
        calc_difficulty_homestead(time, parent_number, parent_diff, parent_time)
    } else {
        calc_difficulty_frontier(time, parent_number, parent_diff, parent_time)
    }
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
