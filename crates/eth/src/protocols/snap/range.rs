//! Port of `eth/protocols/snap/range.go`: hash range helpers of the snap syncer.

use quorum_common::{Hash, U256};

/// Go `hashRange`: a utility to handle ranges of hashes. Split up the hash-space into
/// sections, and 'walk' over the sections.
#[derive(Clone, Debug)]
pub struct HashRange {
    current: U256,
    step: U256,
}

fn to_u256(h: &Hash) -> U256 {
    U256::from_be_bytes(h.0)
}

fn to_hash(v: U256) -> Hash {
    Hash(v.to_be_bytes())
}

impl HashRange {
    /// Go `newHashRange`: creates a new hashRange, initiated at the start position, and with
    /// the step set to fill the desired `num` chunks.
    pub fn new(start: Hash, num: u64) -> HashRange {
        // Go: left = hashSpace - start (hashSpace = 2^256), step = (left + num - 1) / num. With
        // a = left - 1 = MAX - start that is floor((a + num) / num) = a / num + 1 and never
        // leaves 256 bits.
        let s = to_u256(&start);
        let step = (U256::MAX - s) / U256::from(num) + U256::from(1u64);
        HashRange { current: s, step }
    }

    /// Go `Next`: pushes the hash range to the next interval.
    pub fn next(&mut self) -> bool {
        match self.current.overflowing_add(self.step) {
            (_, true) => false,
            (next, false) => {
                self.current = next;
                true
            }
        }
    }

    /// Go `Start`: the first hash in the current interval.
    pub fn start(&self) -> Hash {
        to_hash(self.current)
    }

    /// Go `End`: the last hash in the current interval.
    pub fn end(&self) -> Hash {
        // If the end overflows (non divisible range), return a shorter interval
        match self.current.overflowing_add(self.step) {
            (_, true) => Hash([0xff; 32]),
            (next, false) => to_hash(next - U256::from(1u64)),
        }
    }
}

/// Go `incHash`: the next hash, in lexicographical order (a.k.a plus one).
pub fn inc_hash(h: Hash) -> Hash {
    to_hash(to_u256(&h).wrapping_add(U256::from(1u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Hash {
        let b = hex::decode(s.trim_start_matches("0x")).unwrap();
        let mut out = [0u8; 32];
        out[32 - b.len()..].copy_from_slice(&b);
        Hash(out)
    }

    /// Go `TestHashRanges`: given a starting hash and a density, the hash ranger can correctly
    /// split up the remaining hash space into a fixed number of chunks.
    #[test]
    fn hash_ranges() {
        let f = "0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        let z = Hash::default();
        #[allow(clippy::type_complexity)]
        let tests: Vec<(Hash, u64, Vec<Hash>, Vec<Hash>)> = vec![
            // Simple test case to split the entire hash range into 4 chunks
            (
                z,
                4,
                vec![z, h("0x4000000000000000000000000000000000000000000000000000000000000000"), h("0x8000000000000000000000000000000000000000000000000000000000000000"), h("0xc000000000000000000000000000000000000000000000000000000000000000")],
                vec![h("0x3fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), h("0x7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), h("0xbfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), h(f)],
            ),
            // Split a divisible part of the hash range up into 2 chunks
            (
                h("0x2000000000000000000000000000000000000000000000000000000000000000"),
                2,
                vec![z, h("0x9000000000000000000000000000000000000000000000000000000000000000")],
                vec![h("0x8fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), h(f)],
            ),
            // Split the entire hash range into a non divisible 3 chunks
            (
                z,
                3,
                vec![z, h("0x5555555555555555555555555555555555555555555555555555555555555556"), h("0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaac")],
                vec![h("0x5555555555555555555555555555555555555555555555555555555555555555"), h("0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"), h(f)],
            ),
            // Split a part of hash range into a non divisible 3 chunks
            (
                h("0x2000000000000000000000000000000000000000000000000000000000000000"),
                3,
                vec![z, h("0x6aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"), h("0xb555555555555555555555555555555555555555555555555555555555555556")],
                vec![h("0x6aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), h("0xb555555555555555555555555555555555555555555555555555555555555555"), h(f)],
            ),
            // A meaningful space size for manual verification: 14 hashes left in 3 pieces
            (
                h("0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff0"),
                3,
                vec![z, h("0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff6"), h("0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffc")],
                vec![h("0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff5"), h("0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffb"), h(f)],
            ),
        ];
        for (i, (head, chunks, want_starts, want_ends)) in tests.into_iter().enumerate() {
            let mut r = HashRange::new(head, chunks);
            let mut starts = vec![z];
            let mut ends = vec![r.end()];
            while r.next() {
                starts.push(r.start());
                ends.push(r.end());
            }
            assert_eq!(starts, want_starts, "test {i}: starts mismatch");
            assert_eq!(ends, want_ends, "test {i}: ends mismatch");
        }
    }

    #[test]
    fn inc_hash_wraps_like_uint256() {
        assert_eq!(inc_hash(Hash::default()), h("0x01"));
        assert_eq!(inc_hash(h("0xff")), h("0x0100"));
        assert_eq!(inc_hash(Hash([0xff; 32])), Hash::default());
    }
}
