//! Port of `accounts/abi/argument.go`, `method.go` and `event.go`.

use super::reflect::{self, Dest};
use super::unpack::to_go_type;
use super::{AbiError, Type, TypeKind, Value};
use quorum_common::{keccak256, Hash};
use std::collections::BTreeMap;

/// Go `Argument`: the name of the argument and the corresponding type.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Argument {
    pub name: String,
    pub type_: Type,
    /// indexed is only used by events
    pub indexed: bool,
}

pub type Arguments = Vec<Argument>;

/// Go `ArgumentMarshaling`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArgumentMarshaling {
    pub name: String,
    pub type_: String,
    pub internal_type: String,
    pub components: Vec<ArgumentMarshaling>,
    pub indexed: bool,
}

/// Go `Arguments` methods.
pub trait ArgumentsExt {
    fn non_indexed(&self) -> Arguments;
    fn unpack(&self, data: &[u8]) -> Result<Vec<Value>, AbiError>;
    fn unpack_into_map(&self, v: &mut BTreeMap<String, Value>, data: &[u8]) -> Result<(), AbiError>;
    fn copy(&self, dst: &mut Dest, values: &[Value]) -> Result<(), AbiError>;
    fn unpack_values(&self, data: &[u8]) -> Result<Vec<Value>, AbiError>;
    fn pack_values(&self, args: &[Value]) -> Result<Vec<u8>, AbiError>;
    fn pack(&self, args: &[Value]) -> Result<Vec<u8>, AbiError>;
}

/// The Go zero value for a type (what `reflect.New(t.GetType())` points at).
pub fn zero_value(t: &Type) -> Value {
    use num_bigint::BigInt;
    match t.t {
        TypeKind::Int => Value::Int(BigInt::from(0)),
        TypeKind::Uint => Value::Uint(BigInt::from(0)),
        TypeKind::Bool => Value::Bool(false),
        TypeKind::String => Value::String(String::new()),
        TypeKind::Slice => Value::Slice(vec![]),
        TypeKind::Array => Value::Array((0..t.size).map(|_| zero_value(t.elem.as_ref().unwrap())).collect()),
        TypeKind::Tuple => Value::Tuple(t.tuple_elems.iter().map(zero_value).collect()),
        TypeKind::Address => Value::Address(Default::default()),
        TypeKind::FixedBytes => Value::FixedBytes(vec![0; t.size]),
        TypeKind::Bytes => Value::Bytes(vec![]),
        TypeKind::Hash | TypeKind::FixedPoint => Value::Hash(Default::default()),
        TypeKind::Function => Value::Function([0; 24]),
    }
}

impl ArgumentsExt for [Argument] {
    /// Go `NonIndexed`.
    fn non_indexed(&self) -> Arguments {
        self.iter().filter(|a| !a.indexed).cloned().collect()
    }

    /// Go `Unpack`: performs the operation hexdata -> Go format.
    fn unpack(&self, data: &[u8]) -> Result<Vec<Value>, AbiError> {
        if data.is_empty() {
            if !self.is_empty() {
                return Err(AbiError::new("abi: attempting to unmarshall an empty string while arguments are expected"));
            }
            // Nothing to unmarshal, return default variables
            return Ok(self.non_indexed().iter().map(|a| zero_value(&a.type_)).collect());
        }
        self.unpack_values(data)
    }

    /// Go `UnpackIntoMap`.
    fn unpack_into_map(&self, v: &mut BTreeMap<String, Value>, data: &[u8]) -> Result<(), AbiError> {
        if data.is_empty() {
            if !self.is_empty() {
                return Err(AbiError::new("abi: attempting to unmarshall an empty string while arguments are expected"));
            }
            return Ok(()); // Nothing to unmarshal, return
        }
        let values = self.unpack_values(data)?;
        for (i, arg) in self.non_indexed().iter().enumerate() {
            v.insert(arg.name.clone(), values[i].clone());
        }
        Ok(())
    }

    /// Go `Copy`: performs the operation go format -> provided struct.
    fn copy(&self, dst: &mut Dest, values: &[Value]) -> Result<(), AbiError> {
        if values.is_empty() {
            if !self.is_empty() {
                return Err(AbiError::new(format!("abi: attempting to copy no values while {} arguments are expected", self.len())));
            }
            return Ok(()); // Nothing to copy, return
        }
        if self.len() > 1 {
            return reflect::copy_tuple(self, dst, values);
        }
        reflect::copy_atomic(dst, &values[0])
    }

    /// Go `UnpackValues`.
    fn unpack_values(&self, data: &[u8]) -> Result<Vec<Value>, AbiError> {
        let non_indexed = self.non_indexed();
        let mut retval = Vec::with_capacity(non_indexed.len());
        let mut virtual_args = 0usize;
        for (index, arg) in non_indexed.iter().enumerate() {
            let marshalled = to_go_type((index + virtual_args) * 32, &arg.type_, data);
            if arg.type_.t == TypeKind::Array && !arg.type_.is_dynamic() {
                // static arrays are coded inline; advance by the full array size minus the
                // normal index increment
                virtual_args += arg.type_.type_size() / 32 - 1;
            } else if arg.type_.t == TypeKind::Tuple && !arg.type_.is_dynamic() {
                virtual_args += arg.type_.type_size() / 32 - 1;
            }
            retval.push(marshalled?);
        }
        Ok(retval)
    }

    /// Go `PackValues`.
    fn pack_values(&self, args: &[Value]) -> Result<Vec<u8>, AbiError> {
        self.pack(args)
    }

    /// Go `Pack`: performs the operation Go format -> Hexdata.
    fn pack(&self, args: &[Value]) -> Result<Vec<u8>, AbiError> {
        if args.len() != self.len() {
            return Err(AbiError::new(format!("argument count mismatch: got {} for {}", args.len(), self.len())));
        }
        // variable input is the output appended at the end of packed output
        let mut variable_input = Vec::new();
        // input offset is the bytes offset for packed output
        let mut input_offset: usize = self.iter().map(|a| a.type_.type_size()).sum();
        let mut ret = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let input = &self[i];
            let packed = input.type_.pack(a)?;
            // check for dynamic types
            if input.type_.is_dynamic() {
                ret.extend(super::pack::pack_usize(input_offset));
                input_offset += packed.len();
                variable_input.extend(packed);
            } else {
                ret.extend(packed);
            }
        }
        ret.extend(variable_input);
        Ok(ret)
    }
}

/// Go `FunctionType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FunctionType {
    #[default]
    Constructor,
    Fallback,
    Receive,
    Function,
}

/// Go `Method`: a callable given a `Name` and whether the method is a constant.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Method {
    /// the method name used for internal representation (suffixed for overloads)
    pub name: String,
    /// the raw method name parsed from ABI
    pub raw_name: String,
    pub type_: FunctionType,
    /// the mutability state; may be empty if the abi is generated by a legacy compiler
    pub state_mutability: String,
    /// Legacy indicators generated by compiler before v0.6.0
    pub constant: bool,
    pub payable: bool,
    pub inputs: Arguments,
    pub outputs: Arguments,
    str_: String,
    /// the methods string signature, e.g. "foo(uint32,int256)"
    pub sig: String,
    /// the 4 byte method id
    pub id: Vec<u8>,
}

impl Method {
    /// Go `NewMethod`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(name: &str, raw_name: &str, fun_type: FunctionType, mutability: &str, is_const: bool, is_payable: bool, inputs: Arguments, outputs: Arguments) -> Method {
        let mut types = Vec::with_capacity(inputs.len());
        let mut input_names = Vec::with_capacity(inputs.len());
        let mut output_names = Vec::with_capacity(outputs.len());
        for input in &inputs {
            input_names.push(format!("{} {}", input.type_, input.name));
            types.push(input.type_.string().to_string());
        }
        for output in &outputs {
            let mut s = output.type_.string().to_string();
            if !output.name.is_empty() {
                s += &format!(" {}", output.name);
            }
            output_names.push(s);
        }
        // calculate the signature and method id. Note only function has meaningful signature and id.
        let (mut sig, mut id) = (String::new(), Vec::new());
        if fun_type == FunctionType::Function {
            sig = format!("{}({})", raw_name, types.join(","));
            id = keccak256(sig.as_bytes()).0[..4].to_vec();
        }
        // Extract meaningful state mutability of solidity method. If it's default value, never print it.
        let mut state = mutability.to_string();
        if state == "nonpayable" {
            state = String::new();
        }
        if !state.is_empty() {
            state += " ";
        }
        let identity = match fun_type {
            FunctionType::Fallback => "fallback".to_string(),
            FunctionType::Receive => "receive".to_string(),
            FunctionType::Constructor => "constructor".to_string(),
            FunctionType::Function => format!("function {}", raw_name),
        };
        let str_ = format!("{}({}) {}returns({})", identity, input_names.join(", "), state, output_names.join(", "));
        Method { name: name.into(), raw_name: raw_name.into(), type_: fun_type, state_mutability: mutability.into(), constant: is_const, payable: is_payable, inputs, outputs, str_, sig, id }
    }

    /// Go `IsConstant`: whether the method is read-only.
    pub fn is_constant(&self) -> bool {
        self.state_mutability == "view" || self.state_mutability == "pure" || self.constant
    }

    /// Go `IsPayable`: whether the method can process plain ether transfers.
    pub fn is_payable(&self) -> bool {
        self.state_mutability == "payable" || self.payable
    }
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.str_)
    }
}

/// Go `Event`: an event potentially triggered by the EVM's LOG mechanism.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Event {
    pub name: String,
    pub raw_name: String,
    pub anonymous: bool,
    pub inputs: Arguments,
    str_: String,
    /// e.g. "foo(uint32,int256)"
    pub sig: String,
    /// the canonical representation of the event's signature (topic 0)
    pub id: Hash,
}

impl Event {
    /// Go `NewEvent`: sanitizes the input arguments to remove unnamed arguments.
    pub fn new(name: &str, raw_name: &str, anonymous: bool, mut inputs: Arguments) -> Event {
        let mut names = Vec::with_capacity(inputs.len());
        let mut types = Vec::with_capacity(inputs.len());
        for i in 0..inputs.len() {
            let input = inputs[i].clone();
            if input.name.is_empty() {
                inputs[i] = Argument { name: format!("arg{}", i), indexed: input.indexed, type_: input.type_.clone() };
            }
            names.push(if input.indexed { format!("{} indexed {}", input.type_, inputs[i].name) } else { format!("{} {}", input.type_, inputs[i].name) });
            types.push(input.type_.string().to_string());
        }
        let str_ = format!("event {}({})", raw_name, names.join(", "));
        let sig = format!("{}({})", raw_name, types.join(","));
        let id = keccak256(sig.as_bytes());
        Event { name: name.into(), raw_name: raw_name.into(), anonymous, inputs, str_, sig, id }
    }
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.str_)
    }
}
