//! Port of `accounts/abi`: contract ABI parsing, packing and unpacking.
//!
//! Go drives packing and unpacking through reflection; here the values are the dynamic
//! [`Value`] enum, so the reflection specific parts (struct tags, assignability checks) are
//! mapped to [`reflect::Dest`] and [`reflect::StructField`].

#[cfg(test)]
mod tests;
mod argument;
pub mod bind;
mod pack;
pub mod reflect;
mod topics;
mod ty;
mod unpack;
mod value;

pub use argument::{zero_value, Argument, ArgumentMarshaling, Arguments, ArgumentsExt, Event, FunctionType, Method};
pub use pack::{go_kind, pack_usize, u256_bytes};
pub use reflect::{map_arg_names_to_struct_fields, Dest, StructField};
pub use topics::{make_topics, parse_topics, parse_topics_into_map, TopicRule};
pub use ty::{Type, TypeKind};
pub use unpack::{max_int256, max_uint256, read_fixed_bytes, read_integer, to_go_type};
pub use value::Value;

use crate::keystore::util::{get_field, go_json_parse, json_kind};
use quorum_common::{keccak256, Hash};
use serde_json::Value as Json;
use std::collections::BTreeMap;

/// The error type of the abi package; the message is Go's error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiError(pub String);

impl AbiError {
    pub fn new(s: impl Into<String>) -> AbiError {
        AbiError(s.into())
    }
}

impl std::fmt::Display for AbiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AbiError {}

impl From<crate::Error> for AbiError {
    fn from(e: crate::Error) -> AbiError {
        AbiError(e.to_string())
    }
}

/// Go `ToCamelCase`: converts an under-score string to a camel-case string.
pub fn to_camel_case(input: &str) -> String {
    input
        .split('_')
        .map(|s| {
            if s.is_empty() {
                String::new()
            } else {
                let mut cs = s.chars();
                // Go upper-cases the first byte (s[:1]); for ASCII this equals the first char.
                let first = cs.next().unwrap();
                format!("{}{}", first.to_uppercase(), cs.as_str())
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Go `ABI`: holds information about a contract's context and available invokable methods.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Abi {
    pub constructor: Method,
    pub methods: BTreeMap<String, Method>,
    pub events: BTreeMap<String, Event>,
    /// Additional "special" functions introduced in solidity v0.6.0.
    pub fallback: Method,
    pub receive: Method,
}

fn json_str(obj: &serde_json::Map<String, Json>, name: &str, owner: &str) -> Result<String, AbiError> {
    match get_field(obj, name) {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(s)) => Ok(s.clone()),
        Some(other) => Err(crate::keystore::util::unmarshal_type_error(other, &format!("{}.{}", owner, name), "string").into()),
    }
}

fn json_bool(obj: &serde_json::Map<String, Json>, name: &str, owner: &str) -> Result<bool, AbiError> {
    match get_field(obj, name) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(b)) => Ok(*b),
        Some(other) => Err(crate::keystore::util::unmarshal_type_error(other, &format!("{}.{}", owner, name), "bool").into()),
    }
}

/// Go `ArgumentMarshaling` decoding with `json.Unmarshal`.
fn marshaling_from_json(v: &Json) -> Result<ArgumentMarshaling, AbiError> {
    let obj = match v {
        Json::Object(o) => o,
        Json::Null => return Ok(ArgumentMarshaling::default()),
        other => return Err(AbiError::new(format!("json: cannot unmarshal {} into Go value of type abi.ArgumentMarshaling", json_kind(other)))),
    };
    let mut comps = Vec::new();
    match get_field(obj, "components") {
        None | Some(Json::Null) => {}
        Some(Json::Array(a)) => {
            for c in a {
                comps.push(marshaling_from_json(c)?);
            }
        }
        Some(other) => return Err(crate::keystore::util::unmarshal_type_error(other, "ArgumentMarshaling.Components", "[]abi.ArgumentMarshaling").into()),
    }
    Ok(ArgumentMarshaling {
        name: json_str(obj, "name", "ArgumentMarshaling")?,
        type_: json_str(obj, "type", "ArgumentMarshaling")?,
        internal_type: json_str(obj, "internalType", "ArgumentMarshaling")?,
        components: comps,
        indexed: json_bool(obj, "indexed", "ArgumentMarshaling")?,
    })
}

/// Go `Argument.UnmarshalJSON`.
fn argument_from_json(v: &Json) -> Result<Argument, AbiError> {
    let arg = marshaling_from_json(v).map_err(|e| AbiError::new(format!("argument json err: {}", e)))?;
    let type_ = Type::new(&arg.type_, &arg.internal_type, &arg.components)?;
    Ok(Argument { name: arg.name, type_, indexed: arg.indexed })
}

fn arguments_from_json(obj: &serde_json::Map<String, Json>, name: &str) -> Result<Arguments, AbiError> {
    match get_field(obj, name) {
        None | Some(Json::Null) => Ok(vec![]),
        Some(Json::Array(a)) => a.iter().map(argument_from_json).collect(),
        Some(other) => Err(crate::keystore::util::unmarshal_type_error(other, &format!(".{}", name), "[]abi.Argument").into()),
    }
}

impl Abi {
    /// Go `abi.JSON`: returns a parsed ABI interface and error if it failed. Like Go's
    /// `json.Decoder.Decode`, only the first JSON value of the input is read.
    pub fn from_json(data: &[u8]) -> Result<Abi, AbiError> {
        let first = crate::keystore::first_json_value(data)?;
        Abi::unmarshal_json(first)
    }

    /// Go `ABI.UnmarshalJSON`.
    pub fn unmarshal_json(data: &[u8]) -> Result<Abi, AbiError> {
        let v = go_json_parse(data)?;
        let fields = match &v {
            Json::Array(a) => a.clone(),
            Json::Null => vec![],
            other => return Err(AbiError::new(format!("json: cannot unmarshal {} into Go value of type []struct {{ Type string; Name string; Inputs []abi.Argument; Outputs []abi.Argument; StateMutability string; Constant bool; Payable bool; Anonymous bool }}", json_kind(other)))),
        };
        let mut abi = Abi::default();
        for f in &fields {
            let obj = match f {
                Json::Object(o) => o,
                Json::Null => &serde_json::Map::new(),
                other => return Err(AbiError::new(format!("json: cannot unmarshal {} into Go struct field .{} of type struct", json_kind(other), ""))),
            };
            let type_ = json_str(obj, "type", "")?;
            let name = json_str(obj, "name", "")?;
            let inputs = arguments_from_json(obj, "inputs")?;
            let outputs = arguments_from_json(obj, "outputs")?;
            let state_mutability = json_str(obj, "stateMutability", "")?;
            let constant = json_bool(obj, "constant", "")?;
            let payable = json_bool(obj, "payable", "")?;
            let anonymous = json_bool(obj, "anonymous", "")?;
            match type_.as_str() {
                "constructor" => abi.constructor = Method::new("", "", FunctionType::Constructor, &state_mutability, constant, payable, inputs, vec![]),
                "function" => {
                    let n = abi.overloaded_method_name(&name);
                    abi.methods.insert(n.clone(), Method::new(&n, &name, FunctionType::Function, &state_mutability, constant, payable, inputs, outputs));
                }
                "fallback" => {
                    // New introduced function type in v0.6.0
                    if abi.has_fallback() {
                        return Err(AbiError::new("only single fallback is allowed"));
                    }
                    abi.fallback = Method::new("", "", FunctionType::Fallback, &state_mutability, constant, payable, vec![], vec![]);
                }
                "receive" => {
                    if abi.has_receive() {
                        return Err(AbiError::new("only single receive is allowed"));
                    }
                    if state_mutability != "payable" {
                        return Err(AbiError::new("the statemutability of receive can only be payable"));
                    }
                    abi.receive = Method::new("", "", FunctionType::Receive, &state_mutability, constant, payable, vec![], vec![]);
                }
                "event" => {
                    let n = abi.overloaded_event_name(&name);
                    abi.events.insert(n.clone(), Event::new(&n, &name, anonymous, inputs));
                }
                _ => return Err(AbiError::new(format!("abi: could not recognize type {} of field {}", type_, name))),
            }
        }
        Ok(abi)
    }

    /// Go `Pack`: method call's data consists of method_id, args0, arg1, ... argN.
    pub fn pack(&self, name: &str, args: &[Value]) -> Result<Vec<u8>, AbiError> {
        // Fetch the ABI of the requested method
        if name.is_empty() {
            // constructor
            return self.constructor.inputs.pack(args);
        }
        let method = self.methods.get(name).ok_or_else(|| AbiError::new(format!("method '{}' not found", name)))?;
        let arguments = method.inputs.pack(args)?;
        // Pack up the method ID too if not a constructor and return
        let mut out = method.id.clone();
        out.extend(arguments);
        Ok(out)
    }

    fn get_arguments(&self, name: &str, data: &[u8]) -> Result<Arguments, AbiError> {
        // since there can't be naming collisions with contracts and events, we need to decide
        // whether we're calling a method or an event
        let mut args: Option<Arguments> = None;
        if let Some(method) = self.methods.get(name) {
            if data.len() % 32 != 0 {
                return Err(AbiError::new(format!("abi: improperly formatted output: {} - Bytes: [{}]", String::from_utf8_lossy(data), data.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(" "))));
            }
            args = Some(method.outputs.clone());
        }
        if let Some(event) = self.events.get(name) {
            args = Some(event.inputs.clone());
        }
        // Go tests `args == nil`; a found method or event with no arguments yields an empty
        // (non-nil for JSON `[]`) slice. A method whose JSON has no "outputs" key is a nil slice
        // in Go and fails here; that distinction is not represented (see Uncertain).
        args.ok_or_else(|| AbiError::new("abi: could not locate named method or event"))
    }

    /// Go `Unpack`: unpacks the output according to the abi specification.
    pub fn unpack(&self, name: &str, data: &[u8]) -> Result<Vec<Value>, AbiError> {
        let args = self.get_arguments(name, data)?;
        args.unpack(data)
    }

    /// Go `UnpackIntoInterface`: unpacks the output in `v` according to the abi specification.
    pub fn unpack_into_interface(&self, v: &mut Dest, name: &str, data: &[u8]) -> Result<(), AbiError> {
        let args = self.get_arguments(name, data)?;
        let unpacked = args.unpack(data)?;
        args.copy(v, &unpacked)
    }

    /// Go `UnpackIntoMap`: unpacks a log into the provided map.
    pub fn unpack_into_map(&self, v: &mut BTreeMap<String, Value>, name: &str, data: &[u8]) -> Result<(), AbiError> {
        let args = self.get_arguments(name, data)?;
        args.unpack_into_map(v, data)
    }

    fn overloaded_method_name(&self, raw_name: &str) -> String {
        let mut name = raw_name.to_string();
        let mut idx = 0;
        while self.methods.contains_key(&name) {
            name = format!("{}{}", raw_name, idx);
            idx += 1;
        }
        name
    }

    fn overloaded_event_name(&self, raw_name: &str) -> String {
        let mut name = raw_name.to_string();
        let mut idx = 0;
        while self.events.contains_key(&name) {
            name = format!("{}{}", raw_name, idx);
            idx += 1;
        }
        name
    }

    /// Go `MethodById`: looks up a method by the 4-byte id.
    pub fn method_by_id(&self, sigdata: &[u8]) -> Result<&Method, AbiError> {
        if sigdata.len() < 4 {
            return Err(AbiError::new(format!("data too short ({} bytes) for abi method lookup", sigdata.len())));
        }
        for method in self.methods.values() {
            if method.id == sigdata[..4] {
                return Ok(method);
            }
        }
        Err(AbiError::new(format!("no method with id: {:#x}", HexBytes(&sigdata[..4]))))
    }

    /// Go `EventByID`: looks an event up by its topic hash.
    pub fn event_by_id(&self, topic: &Hash) -> Result<&Event, AbiError> {
        for event in self.events.values() {
            if event.id == *topic {
                return Ok(event);
            }
        }
        // Go formats `topic.Hex()` (a string) with %#x, i.e. the hex of the "0x.." text
        Err(AbiError::new(format!("no event with id: 0x{}", hex::encode(format!("0x{}", hex::encode(topic.0))))))
    }

    /// Go `HasFallback`.
    pub fn has_fallback(&self) -> bool {
        self.fallback.type_ == FunctionType::Fallback
    }

    /// Go `HasReceive`.
    pub fn has_receive(&self) -> bool {
        self.receive.type_ == FunctionType::Receive
    }
}

struct HexBytes<'a>(&'a [u8]);

impl std::fmt::LowerHex for HexBytes<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if f.alternate() {
            f.write_str("0x")?;
        }
        f.write_str(&hex::encode(self.0))
    }
}

/// Go `UnpackRevert`: resolves the abi-encoded revert reason. The reason is abi-encoded as if it
/// were a call to a function `Error(string)`.
pub fn unpack_revert(data: &[u8]) -> Result<String, AbiError> {
    if data.len() < 4 {
        return Err(AbiError::new("invalid data for unpacking"));
    }
    let selector = &keccak256(b"Error(string)").0[..4];
    if data[..4] != *selector {
        return Err(AbiError::new("invalid data for unpacking"));
    }
    let typ = Type::new("string", "", &[]).unwrap();
    let unpacked = vec![Argument { name: String::new(), type_: typ, indexed: false }].unpack(&data[4..])?;
    match &unpacked[0] {
        Value::String(s) => Ok(s.clone()),
        _ => unreachable!(),
    }
}
