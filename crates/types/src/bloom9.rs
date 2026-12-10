//! Port of `core/types/bloom9.go`.

use crate::Log;
use quorum_common::keccak256;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use quorum_rlp::{Decodable, Encodable};
use std::fmt;

/// BloomByteLength represents the number of bytes used in a header log bloom.
pub const BLOOM_BYTE_LENGTH: usize = 256;

/// BloomBitLength represents the number of bits used in a header log bloom.
pub const BLOOM_BIT_LENGTH: usize = 8 * BLOOM_BYTE_LENGTH;

/// Bloom represents a 2048 bit bloom filter.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bloom(pub [u8; BLOOM_BYTE_LENGTH]);

impl Default for Bloom {
    fn default() -> Self {
        Bloom([0u8; BLOOM_BYTE_LENGTH])
    }
}

impl fmt::Debug for Bloom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{}", hex::encode(self.0))
    }
}

/// bloomValues returns the bytes (index-value pairs) to set for the given data.
#[inline]
fn bloom_values(data: &[u8]) -> (usize, u8, usize, u8, usize, u8) {
    let h = keccak256(data).0;
    // The actual bits to flip
    let v1 = 1u8 << (h[1] & 0x7);
    let v2 = 1u8 << (h[3] & 0x7);
    let v3 = 1u8 << (h[5] & 0x7);
    // The indices for the bytes to OR in
    let idx = |a: u8, b: u8| BLOOM_BYTE_LENGTH - ((u16::from_be_bytes([a, b]) & 0x7ff) >> 3) as usize - 1;
    (idx(h[0], h[1]), v1, idx(h[2], h[3]), v2, idx(h[4], h[5]), v3)
}

impl Bloom {
    /// BytesToBloom converts a byte slice to a bloom filter. It panics if b is not of suitable size.
    pub fn from_bytes(b: &[u8]) -> Bloom {
        let mut bloom = Bloom::default();
        bloom.set_bytes(b);
        bloom
    }

    /// SetBytes sets the content of b to the given bytes. It panics if d is not of suitable size.
    pub fn set_bytes(&mut self, d: &[u8]) {
        if self.0.len() < d.len() {
            panic!("bloom bytes too big {} {}", self.0.len(), d.len());
        }
        let n = self.0.len();
        self.0[n - d.len()..].copy_from_slice(d);
    }

    /// Add adds d to the filter. Future calls of Test(d) will return true.
    pub fn add(&mut self, d: &[u8]) {
        let (i1, v1, i2, v2, i3, v3) = bloom_values(d);
        self.0[i1] |= v1;
        self.0[i2] |= v2;
        self.0[i3] |= v3;
    }

    /// Quorum: OrBloom executes an Or operation on the bloom (Go goes through `big.Int`, i.e.
    /// both values are treated as big-endian integers and the result is right-aligned).
    pub fn or_bloom(&mut self, bl: &[u8]) {
        let skip = bl.iter().take_while(|b| **b == 0).count();
        let bl = &bl[skip..];
        if bl.len() > BLOOM_BYTE_LENGTH {
            panic!("bloom bytes too big {} {}", BLOOM_BYTE_LENGTH, bl.len());
        }
        let n = BLOOM_BYTE_LENGTH - bl.len();
        for (d, s) in self.0[n..].iter_mut().zip(bl) {
            *d |= *s;
        }
    }

    /// Bytes returns the backing byte slice of the bloom.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Test checks if the given topic is present in the bloom filter.
    pub fn test(&self, topic: &[u8]) -> bool {
        let (i1, v1, i2, v2, i3, v3) = bloom_values(topic);
        v1 == v1 & self.0[i1] && v2 == v2 & self.0[i2] && v3 == v3 & self.0[i3]
    }

    /// Adds the address and topics of every log (the loop body of Go `CreateBloom`/`LogsBloom`).
    pub fn add_logs(&mut self, logs: &[Log]) {
        for log in logs {
            self.add(&log.address.0);
            for t in &log.topics {
                self.add(&t.0);
            }
        }
    }
}

impl AsRef<[u8]> for Bloom {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// BloomLookup is a convenience-method to check presence in the bloom filter.
pub fn bloom_lookup(bin: &Bloom, topic: impl AsRef<[u8]>) -> bool {
    bin.test(topic.as_ref())
}

/// LogsBloom returns the bloom bytes for the given logs.
pub fn logs_bloom(logs: &[Log]) -> Vec<u8> {
    let mut bin = Bloom::default();
    bin.add_logs(logs);
    bin.0.to_vec()
}

/// Bloom9 returns the bloom filter for the given data (Go's `Bloom9` only right-aligns the
/// data into a 256-byte array).
pub fn bloom9(data: &[u8]) -> Vec<u8> {
    let mut b = Bloom::default();
    b.set_bytes(data);
    b.0.to_vec()
}

impl Serialize for Bloom {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&quorum_common::hexutil::encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bloom {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Bloom::from_text(&s).map_err(serde::de::Error::custom)
    }
}

impl Bloom {
    /// Go `Bloom.UnmarshalText` (`hexutil.UnmarshalFixedText("Bloom", ...)`); the error is the
    /// final Go message text.
    pub fn from_text(s: &str) -> Result<Bloom, String> {
        use crate::jsonutil::{unmarshal_fixed_text, FixedErr};
        match unmarshal_fixed_text("Bloom", s, BLOOM_BYTE_LENGTH) {
            Ok(b) => Ok(Bloom::from_bytes(&b)),
            Err(FixedErr::Plain(m)) => Err(m),
            Err(FixedErr::Dec(e)) => Err(e.to_string()),
        }
    }
}

impl Encodable for Bloom {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::append_bytes(out, &self.0);
    }
}

impl Decodable for Bloom {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        quorum_rlp::decode_fixed::<BLOOM_BYTE_LENGTH>(buf).map(Bloom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quorum_common::Hash;

    #[test]
    fn bloom() {
        let positive = ["testtest", "test", "hallo", "other"];
        let negative = ["tes", "lo"];
        let mut bloom = Bloom::default();
        for d in positive {
            bloom.add(d.as_bytes());
        }
        for d in positive {
            assert!(bloom.test(d.as_bytes()), "expected {d} to test true");
        }
        for d in negative {
            assert!(!bloom.test(d.as_bytes()), "did not expect {d} to test true");
        }
    }

    #[test]
    fn bloom_extensively() {
        let exp: Hash = "0xc8d3ca65cdb4874300a9e39475508f23ed6da09fdbc487f89a2dcf50b09eb263".parse().unwrap();
        let mut b = Bloom::default();
        for i in 0..100 {
            b.add(format!("xxxxxxxxxx data {i} yyyyyyyyyyyyyy").as_bytes());
        }
        assert_eq!(keccak256(&b.0), exp);
        let mut b2 = Bloom::default();
        b2.set_bytes(b.as_bytes());
        assert_eq!(keccak256(&b2.0), exp);
    }

    #[test]
    fn or_bloom_and_json() {
        let mut a = Bloom::default();
        a.add(b"a");
        let mut b = Bloom::default();
        b.add(b"b");
        let mut c = a;
        c.or_bloom(&b.0);
        assert!(c.test(b"a") && c.test(b"b"));
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Bloom>(&s).unwrap(), c);
        let e = serde_json::from_str::<Bloom>("\"0x00\"").unwrap_err();
        assert!(e.to_string().starts_with("hex string has length 2, want 512 for Bloom"), "{e}");
        assert!(logs_bloom(&[]).iter().all(|b| *b == 0));
    }
}
