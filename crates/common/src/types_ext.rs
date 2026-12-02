//! Remaining parts of Go `common/types.go`: formatting verbs, base64 helpers, `IsHexAddress`,
//! `Unprefixed*`, `MixedcaseAddress`, the Quorum `EncryptedPayloadHash(es)` helpers and
//! `DecryptRequest`.

use crate::{base64, bytes, hexutil, Address, Bytes, EncryptedPayloadHash, Hash, ScanError};
use num_bigint::{BigInt, Sign};
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use std::collections::HashSet;
use std::fmt;

/// Go `common.HashLength`.
pub const HASH_LENGTH: usize = 32;
/// Go `common.AddressLength`.
pub const ADDRESS_LENGTH: usize = 20;
/// Go `common.EncryptedPayloadHashLength`: length of the hash returned by the private tx manager.
pub const ENCRYPTED_PAYLOAD_HASH_LENGTH: usize = 64;

/// Go `common.ErrNotPrivateContract`.
pub const ERR_NOT_PRIVATE_CONTRACT: &str = "the provided address is not a private contract";
/// Go `common.ErrNoAccountExtraData`.
pub const ERR_NO_ACCOUNT_EXTRA_DATA: &str = "no account extra data found";

/// Error of the `Base64To*` helpers; the text is Go's
/// `unable to convert base64 string <s> to <Type>. Cause: <err>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base64Error(pub String);

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Base64Error {}

fn base64_error(b64: &str, typ: &str, cause: base64::CorruptInputError) -> Base64Error {
    Base64Error(format!("unable to convert base64 string {b64} to {typ}. Cause: {cause}"))
}

/// Go `fmt.Print` of a byte array: `[1 2 3]`.
fn go_byte_array(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 4);
    s.push('[');
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&x.to_string());
    }
    s.push(']');
    s
}

/// What `database/sql` hands to `Scan`: a byte slice or something else (named by its Go type).
#[derive(Debug, Clone, Copy)]
pub enum ScanSource<'a> {
    Bytes(&'a [u8]),
    /// Any non-`[]byte` value; carries the Go `%T` of it (e.g. `int64`).
    Other(&'a str),
}

/// A GraphQL input value (the Go `interface{}` handed to `UnmarshalGraphQL`).
#[derive(Debug, Clone, Copy)]
pub enum GraphqlInput<'a> {
    String(&'a str),
    /// Any non-string input; carries the Go `%T` of it (e.g. `int32`, `float64`, `bool`, `<nil>`).
    Other(&'a str),
}

// ---------------------------------------------------------------------------------------
// Hash
// ---------------------------------------------------------------------------------------

impl Hash {
    /// Go `StringToHash` (dep: Istanbul).
    pub fn from_string(s: &str) -> Hash {
        Hash::from_slice(s.as_bytes())
    }

    /// Go `BigToHash`: big-endian magnitude of `b` (the sign is dropped like `big.Int.Bytes`),
    /// cropped from the left.
    pub fn from_big(b: &BigInt) -> Hash {
        let (_, mag) = b.to_bytes_be();
        // BigInt zero encodes as [0]; Go's Bytes() of zero is empty (same Hash either way).
        Hash::from_slice(&mag)
    }

    /// Go `Hash.Big()`.
    pub fn to_big(&self) -> BigInt {
        BigInt::from_bytes_be(Sign::Plus, &self.0)
    }

    /// Go `HexToHash`.
    pub fn from_hex(s: &str) -> Hash {
        Hash::from_hex_lossy(s)
    }

    /// Go `Hash.Hex()`.
    pub fn hex(&self) -> String {
        hexutil::encode(&self.0)
    }

    /// Go `Hash.TerminalString()`: `abcdef..123456`.
    pub fn terminal_string(&self) -> String {
        format!("{}..{}", hex::encode(&self.0[..3]), hex::encode(&self.0[29..]))
    }

    /// Go `Hash.Format` (`fmt.Formatter`) for the verb `verb`; `alternate` is the `#` flag.
    pub fn go_format(&self, verb: char, alternate: bool) -> String {
        let mut hexb = format!("0x{}", hex::encode(self.0));
        match verb {
            'x' | 'X' => {
                if !alternate {
                    hexb.drain(..2);
                }
                if verb == 'X' {
                    hexb = hexb.to_uppercase();
                }
                hexb
            }
            'v' | 's' => hexb,
            'q' => format!("\"{hexb}\""),
            'd' => go_byte_array(&self.0),
            c => format!("%!{c}(hash={})", hex::encode(self.0)),
        }
    }

    /// Go `Hash.ToBase64()`.
    pub fn to_base64(&self) -> String {
        base64::encode_std(&self.0)
    }

    /// Go `Base64ToHash`: the empty string is the empty hash.
    pub fn from_base64(b64: &str) -> Result<Hash, Base64Error> {
        if b64.is_empty() {
            return Ok(Hash::ZERO);
        }
        let b = base64::decode_std(b64.as_bytes()).map_err(|e| base64_error(b64, "Hash", e))?;
        Ok(Hash::from_slice(&b))
    }

    /// Go `Hash.Scan(src interface{})`.
    pub fn scan_value(&mut self, src: ScanSource<'_>) -> Result<(), ScanError> {
        match src {
            ScanSource::Bytes(b) => self.scan(b),
            ScanSource::Other(t) => Err(ScanError(format!("can't scan {t} into Hash"))),
        }
    }

    /// Go `Hash.ImplementsGraphQLType`.
    pub fn implements_graphql_type(name: &str) -> bool {
        name == "Bytes32"
    }

    /// Go `Hash.UnmarshalGraphQL`.
    pub fn unmarshal_graphql(&mut self, input: GraphqlInput<'_>) -> Result<(), String> {
        match input {
            GraphqlInput::String(s) => {
                *self = Hash::unmarshal_text(s.as_bytes()).map_err(|e| e.to_string())?;
                Ok(())
            }
            GraphqlInput::Other(t) => Err(format!("unexpected type {t} for Hash")),
        }
    }
}

/// Go `common.EmptyHash`.
pub fn empty_hash(h: &Hash) -> bool {
    *h == Hash::ZERO
}

// ---------------------------------------------------------------------------------------
// Address
// ---------------------------------------------------------------------------------------

/// Go `common.IsHexAddress`: optional `0x`/`0X` prefix followed by exactly 40 hex digits.
pub fn is_hex_address(s: &str) -> bool {
    let s = if bytes::has_0x_prefix(s) { &s[2..] } else { s };
    s.len() == 2 * ADDRESS_LENGTH && bytes::is_hex(s)
}

impl Address {
    /// Go `StringToAddress` (dep: Istanbul).
    pub fn from_string(s: &str) -> Address {
        Address::from_slice(s.as_bytes())
    }

    /// Go `BigToAddress`.
    pub fn from_big(b: &BigInt) -> Address {
        let (_, mag) = b.to_bytes_be();
        Address::from_slice(&mag)
    }

    /// Go `HexToAddress`.
    pub fn from_hex(s: &str) -> Address {
        Address::from_hex_lossy(s)
    }

    /// Go `Address.Hex()`: EIP-55 checksummed.
    pub fn hex(&self) -> String {
        self.checksum_hex()
    }

    /// Go `Address.checksumHex`.
    pub fn checksum_hex(&self) -> String {
        self.to_string()
    }

    /// Go `Address.Format` (`fmt.Formatter`) for the verb `verb`; `alternate` is the `#` flag.
    pub fn go_format(&self, verb: char, alternate: bool) -> String {
        match verb {
            'v' | 's' => self.checksum_hex(),
            'q' => format!("\"{}\"", self.checksum_hex()),
            'x' | 'X' => {
                // %x disables the checksum.
                let mut h = format!("0x{}", hex::encode(self.0));
                if !alternate {
                    h.drain(..2);
                }
                if verb == 'X' {
                    h = h.to_uppercase();
                }
                h
            }
            'd' => go_byte_array(&self.0),
            c => format!("%!{c}(address={})", hex::encode(self.0)),
        }
    }

    /// Go `Address.Scan(src interface{})`.
    pub fn scan_value(&mut self, src: ScanSource<'_>) -> Result<(), ScanError> {
        match src {
            ScanSource::Bytes(b) => self.scan(b),
            ScanSource::Other(t) => Err(ScanError(format!("can't scan {t} into Address"))),
        }
    }

    /// Go `Address.ImplementsGraphQLType`.
    pub fn implements_graphql_type(name: &str) -> bool {
        name == "Address"
    }

    /// Go `Address.UnmarshalGraphQL`.
    pub fn unmarshal_graphql(&mut self, input: GraphqlInput<'_>) -> Result<(), String> {
        match input {
            GraphqlInput::String(s) => {
                *self = Address::unmarshal_text(s.as_bytes()).map_err(|e| e.to_string())?;
                Ok(())
            }
            GraphqlInput::Other(t) => Err(format!("unexpected type {t} for Address")),
        }
    }
}

// ---------------------------------------------------------------------------------------
// JSON helper reproducing encoding/json's behaviour for TextUnmarshaler/string targets
// ---------------------------------------------------------------------------------------

/// Visits one JSON value that Go decodes into a string-like target: a JSON string yields
/// `Some(s)`, `null` yields `None` (Go leaves the target untouched) and every other JSON value
/// fails with `json: cannot unmarshal <kind> into Go value of type <go_type>`.
struct GoStringOrNull(&'static str);

fn type_error<E: de::Error>(kind: &str, typ: &str) -> E {
    E::custom(format!("json: cannot unmarshal {kind} into Go value of type {typ}"))
}

impl<'de> Visitor<'de> for GoStringOrNull {
    type Value = Option<String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a JSON string for {}", self.0)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Some(v.to_string()))
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(Some(v))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Err(type_error("bool", self.0))
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Err(type_error("number", self.0))
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Err(type_error("number", self.0))
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Err(type_error("number", self.0))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        Err(type_error("array", self.0))
    }
    fn visit_map<A: de::MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        Err(type_error("object", self.0))
    }
}

fn deserialize_text<'de, D: Deserializer<'de>>(d: D, go_type: &'static str) -> Result<Option<String>, D::Error> {
    d.deserialize_any(GoStringOrNull(go_type))
}

// ---------------------------------------------------------------------------------------
// UnprefixedHash / UnprefixedAddress
// ---------------------------------------------------------------------------------------

macro_rules! unprefixed {
    ($name:ident, $inner:ident, $len:expr, $gotype:expr, $typname:expr, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Debug)]
        pub struct $name(pub $inner);

        impl $name {
            /// Go `UnmarshalText`: decodes from hex; the `0x` prefix is optional.
            pub fn unmarshal_text(input: &[u8]) -> Result<Self, hexutil::Error> {
                let mut out = [0u8; $len];
                hexutil::unmarshal_fixed_unprefixed_text($typname, input, &mut out)?;
                Ok(Self($inner(out)))
            }

            /// Go `MarshalText`: lower-case hex without prefix.
            pub fn marshal_text(&self) -> String {
                hex::encode((self.0).0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.marshal_text())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                match deserialize_text(d, $gotype)? {
                    Some(s) => Self::unmarshal_text(s.as_bytes()).map_err(de::Error::custom),
                    None => Ok(Self::default()),
                }
            }
        }
    };
}

unprefixed!(UnprefixedHash, Hash, 32, "*common.UnprefixedHash", "UnprefixedHash", "Go `common.UnprefixedHash`: a `Hash` marshalled without the `0x` prefix.");
unprefixed!(UnprefixedAddress, Address, 20, "*common.UnprefixedAddress", "UnprefixedAddress", "Go `common.UnprefixedAddress`: an `Address` marshalled without the `0x` prefix.");

// ---------------------------------------------------------------------------------------
// MixedcaseAddress
// ---------------------------------------------------------------------------------------

/// Go `common.MixedcaseAddress`: retains the original string, which may or may not be
/// correctly checksummed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MixedcaseAddress {
    addr: Address,
    original: String,
}

impl MixedcaseAddress {
    /// Go `NewMixedcaseAddress`.
    pub fn new(addr: Address) -> Self {
        MixedcaseAddress { addr, original: addr.hex() }
    }

    /// Go `NewMixedcaseAddressFromString`.
    pub fn from_string(hexaddr: &str) -> Result<Self, &'static str> {
        if !is_hex_address(hexaddr) {
            return Err("invalid address");
        }
        Ok(MixedcaseAddress { addr: Address::from_slice(&bytes::from_hex(hexaddr)), original: hexaddr.to_string() })
    }

    /// Go `UnmarshalJSON` (`input` is the raw JSON value including quotes).
    pub fn unmarshal_json(&mut self, input: &[u8]) -> Result<(), String> {
        let content = hexutil::json_string_content(input)
            .ok_or_else(|| hexutil::JsonError::NonString { typ: "common.Address" }.to_string())?;
        let mut a = [0u8; 20];
        hexutil::unmarshal_fixed_text("common.Address", content, &mut a)
            .map_err(|e| hexutil::wrap_type_error(e, "common.Address").to_string())?;
        // Like Go, the address is already updated when the JSON re-decode below fails.
        self.addr = Address(a);
        let original: String = serde_json::from_slice(input).map_err(|e| e.to_string())?;
        self.original = original;
        Ok(())
    }

    /// Go `MarshalJSON`: `0x` plus the original digits (any `0x`/`0X` prefix is replaced).
    pub fn marshal_json(&self) -> String {
        serde_json::to_string(&self.marshal_string()).expect("string")
    }

    fn marshal_string(&self) -> String {
        let o = &self.original;
        if o.starts_with("0x") || o.starts_with("0X") {
            format!("0x{}", &o[2..])
        } else {
            format!("0x{o}")
        }
    }

    /// Go `Address()`.
    pub fn address(&self) -> Address {
        self.addr
    }

    /// Go `ValidChecksum`.
    pub fn valid_checksum(&self) -> bool {
        self.original == self.addr.hex()
    }

    /// Go `Original()`.
    pub fn original(&self) -> &str {
        &self.original
    }
}

impl fmt::Display for MixedcaseAddress {
    /// Go `String()`: `<original> [chksum ok]` or `<original> [chksum INVALID]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.valid_checksum() {
            write!(f, "{} [chksum ok]", self.original)
        } else {
            write!(f, "{} [chksum INVALID]", self.original)
        }
    }
}

impl Serialize for MixedcaseAddress {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_string())
    }
}

impl<'de> Deserialize<'de> for MixedcaseAddress {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = hexutil::deserialize_go_string(d, "common.Address")?;
        let mut a = [0u8; 20];
        hexutil::unmarshal_fixed_text("common.Address", s.as_bytes(), &mut a)
            .map_err(|e| de::Error::custom(hexutil::wrap_type_error(e, "common.Address")))?;
        Ok(MixedcaseAddress { addr: Address(a), original: s })
    }
}

// ---------------------------------------------------------------------------------------
// EncryptedPayloadHash
// ---------------------------------------------------------------------------------------

impl EncryptedPayloadHash {
    /// Go `BytesToEncryptedPayloadHash`: cropped from the left if longer than 64 bytes.
    pub fn from_bytes(b: &[u8]) -> Self {
        Self::from_slice(b)
    }

    /// Go `Base64ToEncryptedPayloadHash`.
    pub fn from_base64(b64: &str) -> Result<Self, Base64Error> {
        let b = base64::decode_std(b64.as_bytes()).map_err(|e| base64_error(b64, "EncryptedPayloadHash", e))?;
        Ok(Self::from_slice(&b))
    }

    /// Go `Bytes()`.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Go `SetBytes`: crops from the left / left-pads.
    pub fn set_bytes(&mut self, b: &[u8]) {
        *self = Self::from_slice(b);
    }

    /// Go `Hex()`.
    pub fn hex(&self) -> String {
        hexutil::encode(&self.0)
    }

    /// Go `ToBase64()`.
    pub fn to_base64(&self) -> String {
        base64::encode_std(&self.0)
    }

    /// Go `TerminalString()`: `%x…%x` of the first and last three bytes (U+2026 separator).
    pub fn terminal_string(&self) -> String {
        format!("{}…{}", hex::encode(&self.0[..3]), hex::encode(&self.0[ENCRYPTED_PAYLOAD_HASH_LENGTH - 3..]))
    }

    /// Go `BytesTypeRef()`: a `hexutil.Bytes` copy.
    pub fn bytes_type_ref(&self) -> Bytes {
        Bytes(self.0.to_vec())
    }
}

/// Go `common.EmptyEncryptedPayloadHash`.
pub fn empty_encrypted_payload_hash(eph: &EncryptedPayloadHash) -> bool {
    *eph == EncryptedPayloadHash::ZERO
}

/// Go `common.BytesToEncryptedPayloadHash`.
pub fn bytes_to_encrypted_payload_hash(b: &[u8]) -> EncryptedPayloadHash {
    EncryptedPayloadHash::from_slice(b)
}

/// Go `common.Base64ToEncryptedPayloadHash`.
pub fn base64_to_encrypted_payload_hash(b64: &str) -> Result<EncryptedPayloadHash, Base64Error> {
    EncryptedPayloadHash::from_base64(b64)
}

/// Go `common.Base64ToHash`.
pub fn base64_to_hash(b64: &str) -> Result<Hash, Base64Error> {
    Hash::from_base64(b64)
}

/// Go `common.FormatTerminalString`: first and last three bytes of `data`, or all of it if at
/// most 6 bytes; empty for empty input.
pub fn format_terminal_string(data: &[u8]) -> String {
    let l = data.len();
    if l > 0 {
        if l > 6 {
            format!("{}…{}", hex::encode(&data[..3]), hex::encode(&data[l - 3..]))
        } else {
            hex::encode(data)
        }
    } else {
        String::new()
    }
}

/// Go `EncryptedPayloadHash.MarshalJSON`: a base64 string.
impl Serialize for EncryptedPayloadHash {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_base64())
    }
}

/// Go `EncryptedPayloadHash.UnmarshalJSON`.
impl<'de> Deserialize<'de> for EncryptedPayloadHash {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // json.Unmarshal into a Go string: null leaves "" which decodes to the zero hash.
        let s = deserialize_text(d, "string")?.unwrap_or_default();
        EncryptedPayloadHash::from_base64(&s).map_err(de::Error::custom)
    }
}

// ---------------------------------------------------------------------------------------
// EncryptedPayloadHashes
// ---------------------------------------------------------------------------------------

/// Go `common.EncryptedPayloadHashes`: a set of private payload hashes (Go uses a map for fast
/// lookup; iteration order is unspecified, like Go's).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncryptedPayloadHashes(pub HashSet<EncryptedPayloadHash>);

impl EncryptedPayloadHashes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Go `Add`.
    pub fn add(&mut self, eph: EncryptedPayloadHash) {
        self.0.insert(eph);
    }

    /// Go `NotExist`.
    pub fn not_exist(&self, eph: &EncryptedPayloadHash) -> bool {
        !self.0.contains(eph)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &EncryptedPayloadHash> {
        self.0.iter()
    }

    /// Go `ToBase64s`.
    pub fn to_base64s(&self) -> Vec<String> {
        self.0.iter().map(|e| e.to_base64()).collect()
    }

    /// Go `Base64sToEncryptedPayloadHashes`.
    pub fn from_base64s<S: AsRef<str>>(b64s: &[S]) -> Result<Self, Base64Error> {
        let mut ephs = Self::new();
        for b64 in b64s {
            ephs.add(EncryptedPayloadHash::from_base64(b64.as_ref())?);
        }
        Ok(ephs)
    }

    /// Go `UnmarshalJSON`: adds the decoded hashes to the set (existing members are kept).
    pub fn unmarshal_json(&mut self, j: &[u8]) -> Result<(), String> {
        let v: serde_json::Value = serde_json::from_slice(j).map_err(|e| e.to_string())?;
        match v {
            serde_json::Value::Null => Ok(()),
            serde_json::Value::Array(items) => {
                let mut strs = Vec::with_capacity(items.len());
                for it in items {
                    match it {
                        serde_json::Value::String(s) => strs.push(s),
                        other => return Err(go_json_kind_error(&other, "string")),
                    }
                }
                for s in strs {
                    self.add(EncryptedPayloadHash::from_base64(&s).map_err(|e| e.to_string())?);
                }
                Ok(())
            }
            other => Err(go_json_kind_error(&other, "[]string")),
        }
    }

    /// Go `MarshalJSON`: a JSON array of base64 strings.
    pub fn marshal_json(&self) -> String {
        serde_json::to_string(&self.to_base64s()).expect("strings")
    }
}

fn go_json_kind_error(v: &serde_json::Value, typ: &str) -> String {
    let kind = match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    };
    format!("json: cannot unmarshal {kind} into Go value of type {typ}")
}

impl Serialize for EncryptedPayloadHashes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_base64s().serialize(s)
    }
}

impl<'de> Deserialize<'de> for EncryptedPayloadHashes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let mut out = EncryptedPayloadHashes::new();
        out.unmarshal_json(v.to_string().as_bytes()).map_err(de::Error::custom)?;
        Ok(out)
    }
}

impl FromIterator<EncryptedPayloadHash> for EncryptedPayloadHashes {
    fn from_iter<I: IntoIterator<Item = EncryptedPayloadHash>>(iter: I) -> Self {
        EncryptedPayloadHashes(iter.into_iter().collect())
    }
}

// ---------------------------------------------------------------------------------------
// DecryptRequest
// ---------------------------------------------------------------------------------------

mod b64_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::encode_std(b))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        match deserialize_text(d, "[]uint8")? {
            Some(s) => base64::decode_std(s.as_bytes()).map_err(de::Error::custom),
            None => Ok(Vec::new()),
        }
    }
}

/// JSON `null` leaves a Go slice nil, i.e. empty.
fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Go `common.DecryptRequest` (private transaction manager `/decrypt` request). `[]byte`
/// fields are base64 strings in JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DecryptRequest {
    #[serde(rename = "senderKey", default, with = "b64_bytes")]
    pub sender_key: Vec<u8>,
    #[serde(rename = "cipherText", default, with = "b64_bytes")]
    pub cipher_text: Vec<u8>,
    #[serde(rename = "cipherTextNonce", default, with = "b64_bytes")]
    pub cipher_text_nonce: Vec<u8>,
    #[serde(rename = "recipientBoxes", default, deserialize_with = "null_default")]
    pub recipient_boxes: Vec<String>,
    #[serde(rename = "recipientNonce", default, with = "b64_bytes")]
    pub recipient_nonce: Vec<u8>,
    #[serde(rename = "recipientKeys", default, deserialize_with = "null_default")]
    pub recipient_keys: Vec<String>,
}

#[derive(Deserialize)]
struct DecryptRequestRaw {
    #[serde(rename = "senderKey", default, with = "b64_bytes")]
    sender_key: Vec<u8>,
    #[serde(rename = "cipherText", default, with = "b64_bytes")]
    cipher_text: Vec<u8>,
    #[serde(rename = "cipherTextNonce", default, with = "b64_bytes")]
    cipher_text_nonce: Vec<u8>,
    #[serde(rename = "recipientBoxes", default, deserialize_with = "null_default")]
    recipient_boxes: Vec<String>,
    #[serde(rename = "recipientNonce", default, with = "b64_bytes")]
    recipient_nonce: Vec<u8>,
    #[serde(rename = "recipientKeys", default, deserialize_with = "null_default")]
    recipient_keys: Vec<String>,
}

struct DecryptRequestVisitor;

impl<'de> Visitor<'de> for DecryptRequestVisitor {
    type Value = DecryptRequest;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object for common.DecryptRequest")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(DecryptRequest::default())
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(DecryptRequest::default())
    }
    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let r = DecryptRequestRaw::deserialize(de::value::MapAccessDeserializer::new(map))?;
        Ok(DecryptRequest {
            sender_key: r.sender_key,
            cipher_text: r.cipher_text,
            cipher_text_nonce: r.cipher_text_nonce,
            recipient_boxes: r.recipient_boxes,
            recipient_nonce: r.recipient_nonce,
            recipient_keys: r.recipient_keys,
        })
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Err(type_error("bool", "common.DecryptRequest"))
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Err(type_error("number", "common.DecryptRequest"))
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Err(type_error("number", "common.DecryptRequest"))
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Err(type_error("number", "common.DecryptRequest"))
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Err(type_error("string", "common.DecryptRequest"))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        Err(type_error("array", "common.DecryptRequest"))
    }
}

impl<'de> Deserialize<'de> for DecryptRequest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(DecryptRequestVisitor)
    }
}
