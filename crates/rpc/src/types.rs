//! Port of `rpc/types.go`: `BlockNumber`, `BlockNumberOrHash` and the `API` descriptor.

use crate::args::RpcArg;
use crate::json::{kind_name, object_members, skip_ws, unquote};
use crate::service::Service;
use quorum_common::hexutil;
use quorum_common::Hash;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

/// Go `API`: the set of methods offered over the RPC interface.
#[derive(Clone)]
pub struct Api {
    /// Namespace under which the rpc methods of `service` are exposed.
    pub namespace: String,
    /// API version for DApp's.
    pub version: String,
    /// The receiver holding the methods.
    pub service: Service,
    /// Indication if the methods must be considered safe for public use.
    pub public: bool,
}

/// Go `BlockNumber`. It has no `MarshalJSON` in Go, so it serializes as a plain number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PartialOrd, Ord, Hash)]
pub struct BlockNumber(pub i64);

pub const PENDING_BLOCK_NUMBER: BlockNumber = BlockNumber(-2);
pub const LATEST_BLOCK_NUMBER: BlockNumber = BlockNumber(-1);
pub const EARLIEST_BLOCK_NUMBER: BlockNumber = BlockNumber(0);

impl BlockNumber {
    /// Go `BlockNumber.UnmarshalJSON`; `data` is the raw JSON text. The error is the Go error
    /// message.
    pub fn unmarshal_json(data: &[u8]) -> Result<BlockNumber, String> {
        let text = String::from_utf8_lossy(data);
        let mut input = text.trim();
        if input.len() >= 2 && input.starts_with('"') && input.ends_with('"') {
            input = &input[1..input.len() - 1];
        }
        match input {
            "earliest" => return Ok(EARLIEST_BLOCK_NUMBER),
            "latest" => return Ok(LATEST_BLOCK_NUMBER),
            "pending" => return Ok(PENDING_BLOCK_NUMBER),
            _ => {}
        }
        let n = hexutil::decode_u64(input).map_err(|e| e.to_string())?;
        if n > i64::MAX as u64 {
            return Err("block number larger than int64".to_string());
        }
        Ok(BlockNumber(n as i64))
    }

    /// Go `Int64`.
    pub fn int64(self) -> i64 {
        self.0
    }
}

impl Serialize for BlockNumber {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(self.0)
    }
}

crate::rpc_arg_unmarshaler!(BlockNumber, "rpc.BlockNumber", |raw| BlockNumber::unmarshal_json(raw));

/// Go `BlockNumberOrHash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlockNumberOrHash {
    pub block_number: Option<BlockNumber>,
    pub block_hash: Option<Hash>,
    pub require_canonical: bool,
}

impl BlockNumberOrHash {
    /// Go `BlockNumberOrHashWithNumber`.
    pub fn with_number(n: BlockNumber) -> BlockNumberOrHash {
        BlockNumberOrHash { block_number: Some(n), block_hash: None, require_canonical: false }
    }

    /// Go `BlockNumberOrHashWithHash`.
    pub fn with_hash(h: Hash, canonical: bool) -> BlockNumberOrHash {
        BlockNumberOrHash { block_number: None, block_hash: Some(h), require_canonical: canonical }
    }

    /// Go `Number`.
    pub fn number(&self) -> (BlockNumber, bool) {
        match self.block_number {
            Some(n) => (n, true),
            None => (BlockNumber(0), false),
        }
    }

    /// Go `Hash`.
    pub fn hash(&self) -> (Hash, bool) {
        match self.block_hash {
            Some(h) => (h, true),
            None => (Hash::default(), false),
        }
    }

    /// Decodes the object form (`json.Unmarshal` into the `erased` struct). `None` means the
    /// struct decode failed (any field error), which makes Go fall back to the string form.
    fn decode_object(data: &[u8]) -> Option<BlockNumberOrHash> {
        let i = skip_ws(data, 0);
        match data.get(i) {
            // JSON null leaves the struct untouched and is not an error.
            Some(b'n') => return Some(BlockNumberOrHash::default()),
            Some(b'{') => {}
            _ => return None,
        }
        let mut e = BlockNumberOrHash::default();
        let mut ok = true;
        for (k, v) in object_members(data) {
            let key = fold(&unquote(k));
            if key == "blocknumber" {
                if v == b"null" {
                    e.block_number = None;
                } else {
                    match BlockNumber::unmarshal_json(v) {
                        Ok(n) => e.block_number = Some(n),
                        Err(_) => ok = false,
                    }
                }
            } else if key == "blockhash" {
                if v == b"null" {
                    e.block_hash = None;
                } else {
                    match Hash::unmarshal_json(v) {
                        Ok(h) => e.block_hash = Some(h),
                        Err(_) => ok = false,
                    }
                }
            } else if key == "requirecanonical" {
                match v.first() {
                    Some(b't') => e.require_canonical = true,
                    Some(b'f') => e.require_canonical = false,
                    Some(b'n') => {}
                    _ => ok = false,
                }
            }
        }
        if ok {
            Some(e)
        } else {
            None
        }
    }

    /// Go `BlockNumberOrHash.UnmarshalJSON`; `data` is the raw JSON text.
    pub fn unmarshal_json(data: &[u8]) -> Result<BlockNumberOrHash, String> {
        if let Some(e) = Self::decode_object(data) {
            if e.block_number.is_some() && e.block_hash.is_some() {
                return Err("cannot specify both BlockHash and BlockNumber, choose one or the other".to_string());
            }
            return Ok(e);
        }
        let i = skip_ws(data, 0);
        let first = data.get(i).copied().unwrap_or(b'n');
        if first != b'"' {
            return Err(format!("json: cannot unmarshal {} into Go value of type string", kind_name(first)));
        }
        let input = unquote(data);
        match input.as_str() {
            "earliest" => Ok(BlockNumberOrHash::with_number(EARLIEST_BLOCK_NUMBER)),
            "latest" => Ok(BlockNumberOrHash::with_number(LATEST_BLOCK_NUMBER)),
            "pending" => Ok(BlockNumberOrHash::with_number(PENDING_BLOCK_NUMBER)),
            _ => {
                if input.len() == 66 {
                    let h = Hash::unmarshal_text(input.as_bytes()).map_err(|e| e.to_string())?;
                    Ok(BlockNumberOrHash { block_number: None, block_hash: Some(h), require_canonical: false })
                } else {
                    let n = hexutil::decode_u64(&input).map_err(|e| e.to_string())?;
                    if n > i64::MAX as u64 {
                        return Err("blocknumber too high".to_string());
                    }
                    Ok(BlockNumberOrHash::with_number(BlockNumber(n as i64)))
                }
            }
        }
    }
}

fn fold(key: &str) -> String {
    key.chars()
        .map(|c| match c {
            '\u{17f}' => 's',
            '\u{212a}' => 'k',
            c => c.to_ascii_lowercase(),
        })
        .collect()
}

impl Serialize for BlockNumberOrHash {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let n = self.block_number.is_some() as usize + self.block_hash.is_some() as usize + self.require_canonical as usize;
        let mut st = s.serialize_struct("BlockNumberOrHash", n)?;
        if let Some(bn) = &self.block_number {
            st.serialize_field("blockNumber", bn)?;
        }
        if let Some(bh) = &self.block_hash {
            st.serialize_field("blockHash", bh)?;
        }
        if self.require_canonical {
            st.serialize_field("requireCanonical", &true)?;
        }
        st.end()
    }
}

crate::rpc_arg_unmarshaler!(BlockNumberOrHash, "rpc.BlockNumberOrHash", |raw| BlockNumberOrHash::unmarshal_json(raw));

// `RpcArg` is used by the macro-generated impls above.
#[allow(unused_imports)]
use RpcArg as _;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::check_valid;

    /// Mimics `json.Unmarshal(input, &x)`: syntax check first, then the type's decoder.
    fn unmarshal_bn(input: &str) -> Result<BlockNumber, String> {
        check_valid(input.as_bytes())?;
        BlockNumber::unmarshal_json(input.as_bytes())
    }

    fn unmarshal_bnh(input: &str) -> Result<BlockNumberOrHash, String> {
        check_valid(input.as_bytes())?;
        BlockNumberOrHash::unmarshal_json(input.as_bytes())
    }

    /// Port of Go `TestBlockNumberJSONUnmarshal`.
    #[test]
    fn block_number_json_unmarshal() {
        let max = BlockNumber(i64::MAX);
        let tests: Vec<(&str, bool, BlockNumber)> = vec![
            (r#""0x""#, true, BlockNumber(0)),
            (r#""0x0""#, false, BlockNumber(0)),
            (r#""0X1""#, false, BlockNumber(1)),
            (r#""0x00""#, true, BlockNumber(0)),
            (r#""0x01""#, true, BlockNumber(0)),
            (r#""0x1""#, false, BlockNumber(1)),
            (r#""0x12""#, false, BlockNumber(18)),
            (r#""0x7fffffffffffffff""#, false, max),
            (r#""0x8000000000000000""#, true, BlockNumber(0)),
            ("0", true, BlockNumber(0)),
            (r#""ff""#, true, BlockNumber(0)),
            (r#""pending""#, false, PENDING_BLOCK_NUMBER),
            (r#""latest""#, false, LATEST_BLOCK_NUMBER),
            (r#""earliest""#, false, EARLIEST_BLOCK_NUMBER),
            ("someString", true, BlockNumber(0)),
            (r#""""#, true, BlockNumber(0)),
            ("", true, BlockNumber(0)),
        ];
        for (i, (input, must_fail, expected)) in tests.into_iter().enumerate() {
            let r = unmarshal_bn(input);
            match (must_fail, &r) {
                (true, Ok(_)) => panic!("Test {} should fail", i),
                (false, Err(e)) => panic!("Test {} should pass but got err: {}", i, e),
                _ => {}
            }
            assert_eq!(r.unwrap_or_default(), expected, "Test {}", i);
        }
    }

    /// Port of Go `TestBlockNumberOrHash_UnmarshalJSON`.
    #[test]
    fn block_number_or_hash_unmarshal_json() {
        let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
        let h0 = Hash::default();
        let wn = |n: i64| BlockNumberOrHash::with_number(BlockNumber(n));
        let empty = BlockNumberOrHash::default();
        let tests: Vec<(String, bool, BlockNumberOrHash)> = vec![
            (r#""0x""#.into(), true, empty),
            (r#""0x0""#.into(), false, wn(0)),
            (r#""0X1""#.into(), false, wn(1)),
            (r#""0x00""#.into(), true, empty),
            (r#""0x01""#.into(), true, empty),
            (r#""0x1""#.into(), false, wn(1)),
            (r#""0x12""#.into(), false, wn(18)),
            (r#""0x7fffffffffffffff""#.into(), false, wn(i64::MAX)),
            (r#""0x8000000000000000""#.into(), true, empty),
            ("0".into(), true, empty),
            (r#""ff""#.into(), true, empty),
            (r#""pending""#.into(), false, wn(-2)),
            (r#""latest""#.into(), false, wn(-1)),
            (r#""earliest""#.into(), false, wn(0)),
            ("someString".into(), true, empty),
            (r#""""#.into(), true, empty),
            ("".into(), true, empty),
            (format!("\"{}\"", zero), false, BlockNumberOrHash::with_hash(h0, false)),
            (format!("{{\"blockHash\":\"{}\"}}", zero), false, BlockNumberOrHash::with_hash(h0, false)),
            (format!("{{\"blockHash\":\"{}\",\"requireCanonical\":false}}", zero), false, BlockNumberOrHash::with_hash(h0, false)),
            (format!("{{\"blockHash\":\"{}\",\"requireCanonical\":true}}", zero), false, BlockNumberOrHash::with_hash(h0, true)),
            (r#"{"blockNumber":"0x1"}"#.into(), false, wn(1)),
            (r#"{"blockNumber":"pending"}"#.into(), false, wn(-2)),
            (r#"{"blockNumber":"latest"}"#.into(), false, wn(-1)),
            (r#"{"blockNumber":"earliest"}"#.into(), false, wn(0)),
            (format!("{{\"blockNumber\":\"0x1\", \"blockHash\":\"{}\"}}", zero), true, empty),
        ];
        for (i, (input, must_fail, expected)) in tests.into_iter().enumerate() {
            let r = unmarshal_bnh(&input);
            match (must_fail, &r) {
                (true, Ok(_)) => panic!("Test {} should fail", i),
                (false, Err(e)) => panic!("Test {} should pass but got err: {}", i, e),
                _ => {}
            }
            let got = r.unwrap_or_default();
            assert_eq!(got.hash(), expected.hash(), "Test {}", i);
            assert_eq!(got.number(), expected.number(), "Test {}", i);
            assert_eq!(got.require_canonical, expected.require_canonical, "Test {}", i);
        }
    }

    #[test]
    fn error_texts() {
        assert_eq!(unmarshal_bn(r#""0x8000000000000000""#).unwrap_err(), "block number larger than int64");
        assert_eq!(unmarshal_bn(r#""ff""#).unwrap_err(), "hex string without 0x prefix");
        assert_eq!(unmarshal_bn(r#""0x""#).unwrap_err(), "hex string \"0x\"");
        assert_eq!(unmarshal_bn(r#""0x01""#).unwrap_err(), "hex number with leading zero digits");
        assert_eq!(unmarshal_bnh(r#""0x8000000000000000""#).unwrap_err(), "blocknumber too high");
        assert_eq!(
            unmarshal_bnh(r#"{"blockNumber":"0x1","blockHash":"0x0000000000000000000000000000000000000000000000000000000000000000"}"#).unwrap_err(),
            "cannot specify both BlockHash and BlockNumber, choose one or the other"
        );
        // a bad field falls back to the string form, whose error is about the type
        assert_eq!(
            unmarshal_bnh(r#"{"blockNumber":"0x01"}"#).unwrap_err(),
            "json: cannot unmarshal object into Go value of type string"
        );
        assert_eq!(unmarshal_bnh("0").unwrap_err(), "json: cannot unmarshal number into Go value of type string");
        // null is a no-op
        assert_eq!(unmarshal_bnh("null").unwrap(), BlockNumberOrHash::default());
    }

    #[test]
    fn serialization() {
        assert_eq!(serde_json::to_string(&LATEST_BLOCK_NUMBER).unwrap(), "-1");
        assert_eq!(serde_json::to_string(&BlockNumberOrHash::with_number(BlockNumber(5))).unwrap(), r#"{"blockNumber":5}"#);
        let h = BlockNumberOrHash::with_hash(Hash::default(), true);
        assert_eq!(
            serde_json::to_string(&h).unwrap(),
            r#"{"blockHash":"0x0000000000000000000000000000000000000000000000000000000000000000","requireCanonical":true}"#
        );
    }
}
