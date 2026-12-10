//! Port of `accounts/abi/topics.go`.

use super::unpack::to_go_type;
use super::{AbiError, Argument, Type, TypeKind, Value};
use num_bigint::BigInt;
use quorum_common::{keccak256, Address, Hash};
use std::collections::BTreeMap;

/// One element of a filter query rule, the Rust form of the `interface{}` values `MakeTopics`
/// switches over.
#[derive(Clone, Debug, PartialEq)]
pub enum TopicRule {
    Hash(Hash),
    Address(Address),
    BigInt(BigInt),
    Bool(bool),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    String(String),
    Bytes(Vec<u8>),
    /// any static byte array (`[N]byte`)
    FixedBytes(Vec<u8>),
    /// a value of any unsupported Go type, named for the error text (`%T`)
    Unsupported(String),
}

fn put_right(topic: &mut [u8; 32], blob: &[u8]) -> Result<(), AbiError> {
    if blob.len() > 32 {
        return Err(AbiError::new("abi: indexed value does not fit into a topic"));
    }
    topic[32 - blob.len()..].copy_from_slice(blob);
    Ok(())
}

fn uint_blob(v: u64) -> Vec<u8> {
    BigInt::from(v).to_bytes_be().1.tap_zero()
}

trait TapZero {
    fn tap_zero(self) -> Vec<u8>;
}
impl TapZero for Vec<u8> {
    /// `big.Int.Bytes()` of zero is empty
    fn tap_zero(self) -> Vec<u8> {
        if self == [0] {
            vec![]
        } else {
            self
        }
    }
}

/// Go `MakeTopics`: converts a filter query argument list into a filter topic set.
pub fn make_topics(query: &[Vec<TopicRule>]) -> Result<Vec<Vec<Hash>>, AbiError> {
    let mut topics: Vec<Vec<Hash>> = vec![Vec::new(); query.len()];
    for (i, filter) in query.iter().enumerate() {
        for rule in filter {
            let mut topic = [0u8; 32];
            match rule {
                TopicRule::Hash(h) => topic.copy_from_slice(&h.0),
                TopicRule::Address(a) => topic[12..].copy_from_slice(&a.0),
                TopicRule::BigInt(n) => put_right(&mut topic, &n.magnitude().to_bytes_be().tap_zero())?,
                TopicRule::Bool(b) => {
                    if *b {
                        topic[31] = 1;
                    }
                }
                TopicRule::I8(v) => topic[..].copy_from_slice(&gen_int_type(*v as i64, 1)),
                TopicRule::I16(v) => topic[..].copy_from_slice(&gen_int_type(*v as i64, 2)),
                TopicRule::I32(v) => topic[..].copy_from_slice(&gen_int_type(*v as i64, 4)),
                TopicRule::I64(v) => topic[..].copy_from_slice(&gen_int_type(*v, 8)),
                TopicRule::U8(v) => put_right(&mut topic, &uint_blob(*v as u64))?,
                TopicRule::U16(v) => put_right(&mut topic, &uint_blob(*v as u64))?,
                TopicRule::U32(v) => put_right(&mut topic, &uint_blob(*v as u64))?,
                TopicRule::U64(v) => put_right(&mut topic, &uint_blob(*v))?,
                TopicRule::String(s) => topic.copy_from_slice(&keccak256(s.as_bytes()).0),
                TopicRule::Bytes(b) => topic.copy_from_slice(&keccak256(b).0),
                // static byte array
                TopicRule::FixedBytes(b) => {
                    if b.len() > 32 {
                        return Err(AbiError::new("abi: byte array longer than a topic"));
                    }
                    topic[..b.len()].copy_from_slice(b);
                }
                TopicRule::Unsupported(ty) => return Err(AbiError::new(format!("unsupported indexed type: {}", ty))),
            }
            topics[i].push(Hash(topic));
        }
    }
    Ok(topics)
}

fn gen_int_type(rule: i64, size: u32) -> [u8; 32] {
    let mut topic = [0u8; 32];
    if rule < 0 {
        // if a rule is negative, we need to put it into two's complement, extended to 32 bytes.
        topic = [255u8; 32];
    }
    for i in 0..size {
        topic[32 - i as usize - 1] = (rule >> (i * 8)) as u8;
    }
    topic
}

/// Go `ParseTopics`: converts the indexed topic fields into actual log field values, keyed by
/// the Go struct field name (`ToCamelCase(arg.Name)`).
pub fn parse_topics(fields: &[Argument], topics: &[Hash]) -> Result<BTreeMap<String, Value>, AbiError> {
    let mut out = BTreeMap::new();
    parse_topic_with_setter(fields, topics, |arg, v| {
        out.insert(super::to_camel_case(&arg.name), v);
    })?;
    Ok(out)
}

/// Go `ParseTopicsIntoMap`: converts the indexed topic field-value pairs into map key-value pairs.
pub fn parse_topics_into_map(out: &mut BTreeMap<String, Value>, fields: &[Argument], topics: &[Hash]) -> Result<(), AbiError> {
    parse_topic_with_setter(fields, topics, |arg, v| {
        out.insert(arg.name.clone(), v);
    })
}

/// Go `parseTopicWithSetter`. Note, dynamic types cannot be reconstructed since they get mapped
/// to Keccak256 hashes as the topic value!
fn parse_topic_with_setter(fields: &[Argument], topics: &[Hash], mut setter: impl FnMut(&Argument, Value)) -> Result<(), AbiError> {
    // Sanity check that the fields and topics match up
    if fields.len() != topics.len() {
        return Err(AbiError::new("topic/field count mismatch"));
    }
    // Iterate over all the fields and reconstruct them from topics
    for (i, arg) in fields.iter().enumerate() {
        if !arg.indexed {
            return Err(AbiError::new("non-indexed field in topic reconstruction"));
        }
        let reconstr = match arg.type_.t {
            TypeKind::Tuple => return Err(AbiError::new("tuple type in topic reconstruction")),
            // Array types (including strings and bytes) have their keccak256 hashes stored in the
            // topic- not a hash whose bytes can be decoded to the actual value
            TypeKind::String | TypeKind::Bytes | TypeKind::Slice | TypeKind::Array => Value::Hash(topics[i]),
            TypeKind::Function => {
                if u64::from_be_bytes(topics[i].0[0..8].try_into().unwrap()) != 0 {
                    return Err(AbiError::new(format!("bind: got improperly encoded function type, got {}", super::unpack::go_byte_slice(&topics[i].0))));
                }
                let mut tmp = [0u8; 24];
                tmp.copy_from_slice(&topics[i].0[8..32]);
                Value::Function(tmp)
            }
            _ => to_go_type(0, &arg.type_, &topics[i].0)?,
        };
        // Use the setter function to store the value
        setter(arg, reconstr);
    }
    Ok(())
}

#[allow(dead_code)]
fn _t(_: &Type) {}
