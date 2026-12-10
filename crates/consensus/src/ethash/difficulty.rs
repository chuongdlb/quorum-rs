//! Port of `consensus/ethash/difficulty.go` (the 256-bit fast paths) together with the
//! arbitrary precision calculators of `consensus.go` (`makeDifficultyCalculator`,
//! `calcDifficultyHomestead`, `calcDifficultyFrontier`).

use num_integer::Integer;
use quorum_common::math::num_bigint::BigInt;
use quorum_common::math::u256_to_bigint;
use quorum_common::U256;
use quorum_types::{Header, EMPTY_UNCLE_HASH};

/// frontierDurationLimit is for Frontier: the decision boundary on the blocktime duration
/// used to determine whether difficulty should go up or down.
const FRONTIER_DURATION_LIMIT: u64 = 13;
/// minimumDifficulty The minimum that the difficulty may ever be.
const MINIMUM_DIFFICULTY: u64 = 131072;
/// expDiffPeriod is the exponential difficulty period
const EXP_DIFF_PERIOD_UINT: u64 = 100000;
/// difficultyBoundDivisorBitShift is the bound divisor of the difficulty (2048), this is the
/// right-shift to use for the division.
const DIFFICULTY_BOUND_DIVISOR: usize = 11;

fn low_u64(v: &U256) -> u64 {
    v.as_limbs()[0]
}

/// `CalcDifficultyFrontierU256` is the difficulty adjustment algorithm. It returns the
/// difficulty that a new block should have when created at time given the parent block's time
/// and difficulty. The calculation uses the Frontier rules.
pub fn calc_difficulty_frontier_u256(time: u64, parent: &Header) -> U256 {
    // block_diff = pdiff + pdiff / 2048 * (1 if time - ptime < 13 else -1) + int(2^((num // 100000) - 2))
    let mut p_diff = parent.difficulty;
    let adjust = p_diff >> DIFFICULTY_BOUND_DIVISOR; // adjust: pDiff / 2048

    if time.wrapping_sub(parent.time) < FRONTIER_DURATION_LIMIT {
        p_diff = p_diff.wrapping_add(adjust);
    } else {
        p_diff = p_diff.wrapping_sub(adjust);
    }
    if p_diff < U256::from(MINIMUM_DIFFICULTY) {
        p_diff = U256::from(MINIMUM_DIFFICULTY);
    }
    // 'pdiff' now contains: pdiff + pdiff / 2048 * (1 if time - ptime < 13 else -1)
    let period_count = low_u64(&parent.number).wrapping_add(1) / EXP_DIFF_PERIOD_UINT;
    if period_count > 1 {
        // diff = diff + 2^(periodCount - 2)
        let exp_diff = U256::from(1u64) << (period_count - 2) as usize; // expdiff: 2 ^ (periodCount -2)
        p_diff = p_diff.wrapping_add(exp_diff);
    }
    p_diff
}

/// `CalcDifficultyHomesteadU256` is the difficulty adjustment algorithm. The calculation uses
/// the Homestead rules.
pub fn calc_difficulty_homestead_u256(time: u64, parent: &Header) -> U256 {
    // https://github.com/ethereum/EIPs/blob/master/EIPS/eip-2.md
    // block_diff = pdiff + pdiff / 2048 * max(1 - (time - ptime) / 10, -99) + 2 ^ int((num / 100000) - 2))
    //
    // Our modification, to use unsigned ints:
    // block_diff = pdiff - pdiff / 2048 * max((time - ptime) / 10 - 1, 99) + 2 ^ int((num / 100000) - 2))
    let mut p_diff = parent.difficulty;
    let mut adjust = p_diff >> DIFFICULTY_BOUND_DIVISOR; // adjust: pDiff / 2048

    let mut x = time.wrapping_sub(parent.time) / 10; // (time - ptime) / 10)
    let mut neg = true;
    if x == 0 {
        x = 1;
        neg = false;
    } else if x >= 100 {
        x = 99;
    } else {
        x -= 1;
    }
    adjust = adjust.wrapping_mul(U256::from(x)); // adjust: (pdiff / 2048) * max((time - ptime) / 10 - 1, 99)
    if neg {
        p_diff = p_diff.wrapping_sub(adjust);
    } else {
        p_diff = p_diff.wrapping_add(adjust);
    }
    if p_diff < U256::from(MINIMUM_DIFFICULTY) {
        p_diff = U256::from(MINIMUM_DIFFICULTY);
    }
    // for the exponential factor, a.k.a "the bomb": diff = diff + 2^(periodCount - 2)
    let period_count = low_u64(&parent.number).wrapping_add(1) / EXP_DIFF_PERIOD_UINT;
    if period_count > 1 {
        let exp_factor = U256::from(1u64) << (period_count - 2) as usize;
        p_diff = p_diff.wrapping_add(exp_factor);
    }
    p_diff
}

/// `MakeDifficultyCalculatorU256` creates a difficultyCalculator with the given bomb-delay.
/// The difficulty is calculated with Byzantium rules, which differs from Homestead in how
/// uncles affect the calculation.
pub fn make_difficulty_calculator_u256(bomb_delay: u64) -> impl Fn(u64, &Header) -> U256 {
    // Note, the calculations below looks at the parent number, which is 1 below the block
    // number. Thus we remove one from the delay given
    let bomb_delay_from_parent = bomb_delay.wrapping_sub(1);
    move |time, parent| {
        // https://github.com/ethereum/EIPs/issues/100
        // pDiff = parent.difficulty; BLOCK_DIFF_FACTOR = 9
        // a = pDiff + (pDiff // BLOCK_DIFF_FACTOR) * adj_factor; b = min(parent.difficulty, MIN_DIFF)
        // child_diff = max(a, b)
        let mut x = time.wrapping_sub(parent.time) / 9; // (block_timestamp - parent_timestamp) // 9
        let c: u64 = if parent.uncle_hash != EMPTY_UNCLE_HASH { 2 } else { 1 };
        let x_neg = x >= c;
        if x_neg {
            // x is now _negative_ adjustment factor
            x -= c; // - ( (t-p)/p -( 2 or 1) )
        } else {
            x = c - x; // (2 or 1) - (t-p)/9
        }
        if x > 99 {
            x = 99; // max(x, 99)
        }
        // parent_diff + (parent_diff / 2048 * max((2 if len(parent.uncles) else 1) - ((timestamp - parent.timestamp) // 9), -99))
        let p_diff = parent.difficulty;
        let mut y = p_diff >> DIFFICULTY_BOUND_DIVISOR; // y: p_diff / 2048
        let z = y.wrapping_mul(U256::from(x)); // z: (p_diff / 2048 ) * (+- adj_factor)

        y = if x_neg { p_diff.wrapping_sub(z) } else { p_diff.wrapping_add(z) };
        // minimum difficulty can ever be (before exponential factor)
        if y < U256::from(MINIMUM_DIFFICULTY) {
            y = U256::from(MINIMUM_DIFFICULTY);
        }
        // calculate a fake block number for the ice-age delay
        // Specification: https://eips.ethereum.org/EIPS/eip-1234
        let p_num = low_u64(&parent.number);
        if p_num >= bomb_delay_from_parent {
            let fake_block_number = p_num - bomb_delay_from_parent;
            if fake_block_number >= 2 * EXP_DIFF_PERIOD_UINT {
                let z = U256::from(1u64) << (fake_block_number / EXP_DIFF_PERIOD_UINT - 2) as usize;
                y = z.wrapping_add(y);
            }
        }
        y
    }
}

fn big(i: i64) -> BigInt {
    BigInt::from(i)
}

/// `big.Int.Exp(2, e, nil)`
fn pow2(e: &BigInt) -> BigInt {
    let e: u64 = e.try_into().expect("difficulty bomb exponent fits in u64");
    BigInt::from(1) << e
}

fn exp_diff_period() -> BigInt {
    big(100000)
}

/// `makeDifficultyCalculator` creates a difficultyCalculator with the given bomb-delay. The
/// difficulty is calculated with Byzantium rules, which differs from Homestead in how uncles
/// affect the calculation.
pub fn make_difficulty_calculator(bomb_delay: BigInt) -> impl Fn(u64, &Header) -> BigInt {
    // Note, the calculations below looks at the parent number, which is 1 below the block
    // number. Thus we remove one from the delay given
    let bomb_delay_from_parent = bomb_delay - big(1);
    move |time, parent| {
        // https://github.com/ethereum/EIPs/issues/100.
        // diff = (parent_diff +
        //         (parent_diff / 2048 * max((2 if len(parent.uncles) else 1) - ((timestamp - parent.timestamp) // 9), -99))
        //        ) + 2^(periodCount - 2)
        let big_time = BigInt::from(time);
        let big_parent_time = BigInt::from(parent.time);
        let parent_diff = u256_to_bigint(parent.difficulty);
        let parent_number = u256_to_bigint(parent.number);

        // (2 if len(parent_uncles) else 1) - (block_timestamp - parent_timestamp) // 9
        let mut x = (big_time - big_parent_time).div_floor(&big(9));
        x = if parent.uncle_hash == EMPTY_UNCLE_HASH { big(1) - x } else { big(2) - x };
        // max((2 if len(parent_uncles) else 1) - (block_timestamp - parent_timestamp) // 9, -99)
        if x < big(-99) {
            x = big(-99);
        }
        // parent_diff + (parent_diff / 2048 * max(..., -99))
        let y = parent_diff.div_floor(&big(2048));
        let mut x = &parent_diff + y * x;

        // minimum difficulty can ever be (before exponential factor)
        if x < big(MINIMUM_DIFFICULTY as i64) {
            x = big(MINIMUM_DIFFICULTY as i64);
        }
        // calculate a fake block number for the ice-age delay
        // Specification: https://eips.ethereum.org/EIPS/eip-1234
        let mut fake_block_number = big(0);
        if parent_number >= bomb_delay_from_parent {
            fake_block_number = &parent_number - &bomb_delay_from_parent;
        }
        // for the exponential factor
        let period_count = fake_block_number.div_floor(&exp_diff_period());

        // the exponential factor, commonly referred to as "the bomb"
        // diff = diff + 2^(periodCount - 2)
        if period_count > big(1) {
            x += pow2(&(period_count - big(2)));
        }
        x
    }
}

/// `calcDifficultyHomestead` is the difficulty adjustment algorithm. The calculation uses the
/// Homestead rules.
pub fn calc_difficulty_homestead(time: u64, parent: &Header) -> BigInt {
    // https://github.com/ethereum/EIPs/blob/master/EIPS/eip-2.md
    // diff = (parent_diff +
    //         (parent_diff / 2048 * max(1 - (block_timestamp - parent_timestamp) // 10, -99))
    //        ) + 2^(periodCount - 2)
    let parent_diff = u256_to_bigint(parent.difficulty);
    let parent_number = u256_to_bigint(parent.number);

    // 1 - (block_timestamp - parent_timestamp) // 10
    let mut x = big(1) - (BigInt::from(time) - BigInt::from(parent.time)).div_floor(&big(10));

    // max(1 - (block_timestamp - parent_timestamp) // 10, -99)
    if x < big(-99) {
        x = big(-99);
    }
    // (parent_diff + parent_diff // 2048 * max(1 - (block_timestamp - parent_timestamp) // 10, -99))
    let y = parent_diff.div_floor(&big(2048));
    let mut x = &parent_diff + y * x;

    // minimum difficulty can ever be (before exponential factor)
    if x < big(MINIMUM_DIFFICULTY as i64) {
        x = big(MINIMUM_DIFFICULTY as i64);
    }
    // for the exponential factor
    let period_count = (parent_number + big(1)).div_floor(&exp_diff_period());

    // the exponential factor, commonly referred to as "the bomb"
    // diff = diff + 2^(periodCount - 2)
    if period_count > big(1) {
        x += pow2(&(period_count - big(2)));
    }
    x
}

/// `calcDifficultyFrontier` is the difficulty adjustment algorithm. The calculation uses the
/// Frontier rules.
pub fn calc_difficulty_frontier(time: u64, parent: &Header) -> BigInt {
    let parent_diff = u256_to_bigint(parent.difficulty);
    let parent_number = u256_to_bigint(parent.number);
    let adjust = parent_diff.div_floor(&big(2048));

    let mut diff = if BigInt::from(time) - BigInt::from(parent.time) < big(13) { &parent_diff + adjust } else { &parent_diff - adjust };
    if diff < big(MINIMUM_DIFFICULTY as i64) {
        diff = big(MINIMUM_DIFFICULTY as i64);
    }

    let period_count = (parent_number + big(1)).div_floor(&exp_diff_period());
    if period_count > big(1) {
        // diff = diff + 2^(periodCount - 2)
        diff += pow2(&(period_count - big(2)));
        if diff < big(MINIMUM_DIFFICULTY as i64) {
            diff = big(MINIMUM_DIFFICULTY as i64);
        }
    }
    diff
}
