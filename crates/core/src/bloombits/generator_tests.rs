//! Port of `core/bloombits/generator_test.go`.

use super::*;
use quorum_types::{Bloom, BLOOM_BIT_LENGTH, BLOOM_BYTE_LENGTH};
use std::cell::Cell;

thread_local! {
    static SEED: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
}

pub(crate) fn rand_u64() -> u64 {
    SEED.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

/// Tests that batched bloom bits are correctly rotated from the input bloom filters.
#[test]
fn test_generator() {
    // Generate the input and the rotated output
    let mut input = vec![[0u8; BLOOM_BYTE_LENGTH]; BLOOM_BIT_LENGTH];
    let mut output = vec![[0u8; BLOOM_BYTE_LENGTH]; BLOOM_BIT_LENGTH];

    for i in 0..BLOOM_BIT_LENGTH {
        for j in 0..BLOOM_BIT_LENGTH {
            let bit = (rand_u64() >> 17) as u8 % 2;

            input[i][j / 8] |= bit << (7 - j % 8) as u8;
            output[BLOOM_BIT_LENGTH - 1 - j][i / 8] |= bit << (7 - i % 8) as u8;
        }
    }
    // Crunch the input through the generator and verify the result
    let mut gen = Generator::new(BLOOM_BIT_LENGTH).expect("failed to create bloombit generator");
    for (i, bloom) in input.iter().enumerate() {
        gen.add_bloom(i, &Bloom(*bloom)).unwrap_or_else(|e| panic!("bloom {i}: failed to add: {e}"));
    }
    for (i, want) in output.iter().enumerate() {
        let have = gen.bitset(i).unwrap_or_else(|e| panic!("output {i}: failed to retrieve bits: {e}"));
        assert_eq!(have, &want[..], "output {i}: bit vector mismatch");
    }
}

#[test]
fn test_generator_errors() {
    assert_eq!(Generator::new(7).err().unwrap().to_string(), "section count not multiple of 8");
    let mut g = Generator::new(8).unwrap();
    assert_eq!(g.bitset(0).unwrap_err().to_string(), "bloom not fully generated yet");
    assert_eq!(g.add_bloom(1, &Bloom::default()).unwrap_err().to_string(), "bloom filter with unexpected index");
    for i in 0..8 {
        g.add_bloom(i, &Bloom::default()).unwrap();
    }
    assert_eq!(g.add_bloom(8, &Bloom::default()).unwrap_err(), Error::SectionOutOfBounds);
    assert_eq!(g.bitset(BLOOM_BIT_LENGTH).unwrap_err(), Error::BloomBitOutOfBounds);
    assert_eq!(Error::SectionOutOfBounds.to_string(), "section out of bounds");
    assert_eq!(Error::BloomBitOutOfBounds.to_string(), "bloom bit out of bounds");
}
