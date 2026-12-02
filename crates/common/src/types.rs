use crate::{hexutil, U256};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

macro_rules! fixed_bytes {
    ($name:ident, $len:expr, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(transparent)]
        pub struct $name(pub [u8; $len]);

        impl $name {
            pub const LEN: usize = $len;
            pub const ZERO: Self = Self([0u8; $len]);

            /// Go `BytesToX` / `SetBytes`: if `b` is longer than the type it is cropped
            /// from the left (rightmost bytes are kept); if shorter it is left-padded.
            pub fn from_slice(b: &[u8]) -> Self {
                let mut out = [0u8; $len];
                let b = if b.len() > $len { &b[b.len() - $len..] } else { b };
                out[$len - b.len()..].copy_from_slice(b);
                Self(out)
            }

            /// Go `HexToX`: accepts an optional 0x prefix and odd length, never fails
            /// (invalid hex yields the zero-extended decodable prefix, like `FromHex`).
            pub fn from_hex_lossy(s: &str) -> Self {
                Self::from_slice(&hexutil::from_hex_lossy(s))
            }

            pub fn as_bytes(&self) -> &[u8] {
                &self.0
            }

            pub fn is_zero(&self) -> bool {
                self.0 == [0u8; $len]
            }

            /// Lower-case 0x-prefixed hex without checksum.
            pub fn to_hex(&self) -> String {
                hexutil::encode(&self.0)
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::ZERO
            }
        }

        impl From<[u8; $len]> for $name {
            fn from(b: [u8; $len]) -> Self {
                Self(b)
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }

        impl fmt::LowerHex for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                if f.alternate() {
                    f.write_str("0x")?;
                }
                f.write_str(&hex::encode(self.0))
            }
        }

        impl FromStr for $name {
            type Err = hexutil::Error;
            /// Strict parse: 0x prefix optional, exact length required.
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
                if s.len() != $len * 2 {
                    return Err(hexutil::Error::Length { want: $len, got_hex_chars: s.len() });
                }
                let mut out = [0u8; $len];
                hex::decode_to_slice(s, &mut out).map_err(|_| hexutil::Error::Syntax)?;
                Ok(Self(out))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.to_hex())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            /// Go `hexutil.UnmarshalFixedJSON`: 0x prefix required, exact length.
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
                if !(s.starts_with("0x") || s.starts_with("0X")) {
                    return Err(de::Error::custom(hexutil::Error::MissingPrefix));
                }
                s.parse().map_err(de::Error::custom)
            }
        }
    };
}

fixed_bytes!(Hash, 32, "32-byte Keccak-256 hash (Go `common.Hash`).");
fixed_bytes!(Address, 20, "20-byte account address (Go `common.Address`).");
fixed_bytes!(
    EncryptedPayloadHash,
    64,
    "64-byte hash of a private transaction payload (Quorum `common.EncryptedPayloadHash`)."
);

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Display for EncryptedPayloadHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Display for Address {
    /// EIP-55 checksummed form, as Go `Address.Hex()` / `String()`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lower = hex::encode(self.0);
        let digest = crate::keccak256(lower.as_bytes());
        let mut out = String::with_capacity(42);
        out.push_str("0x");
        for (i, c) in lower.chars().enumerate() {
            let nibble = if i % 2 == 0 { digest.0[i / 2] >> 4 } else { digest.0[i / 2] & 0x0f };
            if c.is_ascii_alphabetic() && nibble > 7 {
                out.push(c.to_ascii_uppercase());
            } else {
                out.push(c);
            }
        }
        f.write_str(&out)
    }
}

impl Hash {
    /// Big-endian integer view (Go `Hash.Big()`).
    pub fn to_u256(&self) -> U256 {
        U256::from_be_bytes(self.0)
    }

    /// Go `common.BigToHash`.
    pub fn from_u256(v: U256) -> Self {
        Hash(v.to_be_bytes())
    }
}

impl Address {
    /// Go `Address.Hash()`: left-padded to 32 bytes.
    pub fn to_hash(&self) -> Hash {
        Hash::from_slice(&self.0)
    }

    /// Low 160 bits of a 256-bit word (EVM stack value to address).
    pub fn from_u256(v: U256) -> Self {
        Address::from_slice(&v.to_be_bytes::<32>())
    }

    pub fn to_u256(&self) -> U256 {
        self.to_hash().to_u256()
    }
}

/// Variable-length byte string that serialises as 0x-prefixed hex (Go `hexutil.Bytes`).
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn new() -> Self {
        Bytes(Vec::new())
    }
}

impl std::ops::Deref for Bytes {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl std::ops::DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Bytes(v)
    }
}

impl From<&[u8]> for Bytes {
    fn from(v: &[u8]) -> Self {
        Bytes(v.to_vec())
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hexutil::encode(&self.0))
    }
}

impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hexutil::encode(&self.0))
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hexutil::encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        hexutil::decode(&s).map(Bytes).map_err(de::Error::custom)
    }
}
