//! Port of `core/bloombits/generator.go`.

use quorum_types::{Bloom, BLOOM_BIT_LENGTH, BLOOM_BYTE_LENGTH};
use std::fmt;

/// Errors of the generator (`errSectionOutOfBounds`, `errBloomBitOutOfBounds` and the inline
/// `errors.New` values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// errSectionOutOfBounds is returned if the user tried to add more bloom filters to the
    /// batch than available space, or if tries to retrieve above the capacity.
    SectionOutOfBounds,
    /// errBloomBitOutOfBounds is returned if the user tried to retrieve specified bit bloom
    /// above the capacity.
    BloomBitOutOfBounds,
    Other(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SectionOutOfBounds => f.write_str("section out of bounds"),
            Error::BloomBitOutOfBounds => f.write_str("bloom bit out of bounds"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

/// Generator takes a number of bloom filters and generates the rotated bloom bits to be used
/// for batched filtering.
pub struct Generator {
    /// Rotated blooms for per-bit matching
    blooms: Vec<Vec<u8>>,
    /// Number of sections to batch together
    sections: usize,
    /// Next section to set when adding a bloom
    next_sec: usize,
}

impl Generator {
    /// NewGenerator creates a rotated bloom generator that can iteratively fill a batched bloom
    /// filter's bits.
    pub fn new(sections: usize) -> Result<Generator, Error> {
        if sections % 8 != 0 {
            return Err(Error::Other("section count not multiple of 8"));
        }
        Ok(Generator { blooms: vec![vec![0u8; sections / 8]; BLOOM_BIT_LENGTH], sections, next_sec: 0 })
    }

    /// AddBloom takes a single bloom filter and sets the corresponding bit column in memory
    /// accordingly.
    pub fn add_bloom(&mut self, index: usize, bloom: &Bloom) -> Result<(), Error> {
        // Make sure we're not adding more bloom filters than our capacity
        if self.next_sec >= self.sections {
            return Err(Error::SectionOutOfBounds);
        }
        if self.next_sec != index {
            return Err(Error::Other("bloom filter with unexpected index"));
        }
        // Rotate the bloom and insert into our collection
        let byte_index = self.next_sec / 8;
        let bit_index = (7 - self.next_sec % 8) as u8;
        for byt in 0..BLOOM_BYTE_LENGTH {
            let bloom_byte = bloom.0[BLOOM_BYTE_LENGTH - 1 - byt];
            if bloom_byte == 0 {
                continue;
            }
            let base = 8 * byt;
            for k in 0..8 {
                self.blooms[base + k][byte_index] |= ((bloom_byte >> k) & 1) << bit_index;
            }
        }
        self.next_sec += 1;
        Ok(())
    }

    /// Bitset returns the bit vector belonging to the given bit index after all blooms have
    /// been added.
    pub fn bitset(&self, idx: usize) -> Result<&[u8], Error> {
        if self.next_sec != self.sections {
            return Err(Error::Other("bloom not fully generated yet"));
        }
        if idx >= BLOOM_BIT_LENGTH {
            return Err(Error::BloomBitOutOfBounds);
        }
        Ok(&self.blooms[idx])
    }
}
