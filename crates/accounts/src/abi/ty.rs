//! Port of `accounts/abi/type.go`.

use super::{AbiError, ArgumentMarshaling};
use crate::keystore::util::go_atoi;

/// Go's type enumerator (`IntTy`, `UintTy`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    Int,
    Uint,
    Bool,
    String,
    Slice,
    Array,
    Tuple,
    Address,
    FixedBytes,
    Bytes,
    Hash,
    FixedPoint,
    Function,
}

/// Type is the reflection of the supported argument type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Type {
    pub elem: Option<Box<Type>>,
    pub size: usize,
    pub t: TypeKind,
    /// holds the unparsed string for deriving signatures
    string_kind: String,
    /// Raw struct name defined in source code, may be empty.
    pub tuple_raw_name: String,
    /// Type information of all tuple fields
    pub tuple_elems: Vec<Type>,
    /// Raw field name of all tuple fields
    pub tuple_raw_names: Vec<String>,
}

impl Default for Type {
    fn default() -> Type {
        Type { elem: None, size: 0, t: TypeKind::Int, string_kind: String::new(), tuple_raw_name: String::new(), tuple_elems: vec![], tuple_raw_names: vec![] }
    }
}

/// The Go `typeRegex` `([a-zA-Z]+)(([0-9]+)(x([0-9]+))?)?` applied with `FindAllStringSubmatch`
/// (first match only): returns (whole, letters, size part, first digits).
fn type_regex(t: &str) -> Option<(String, String, String, String)> {
    let b = t.as_bytes();
    let start = b.iter().position(|c| c.is_ascii_alphabetic())?;
    let mut i = start;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    let letters = &t[start..i];
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return Some((letters.to_string(), letters.to_string(), String::new(), String::new()));
    }
    let digits = &t[i..j];
    let mut end = j;
    // optional `x([0-9]+)`
    if end < b.len() && b[end] == b'x' {
        let mut k = end + 1;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > end + 1 {
            end = k;
        }
    }
    Some((t[start..end].to_string(), letters.to_string(), t[i..end].to_string(), digits.to_string()))
}

impl Type {
    /// Go `NewType`: creates a new reflection type of abi type given in `t`.
    pub fn new(t: &str, internal_type: &str, components: &[ArgumentMarshaling]) -> Result<Type, AbiError> {
        let mut typ = Type::default();
        // check that array brackets are equal if they exist
        if t.matches('[').count() != t.matches(']').count() {
            return Err(AbiError::new("invalid arg type in abi"));
        }
        typ.string_kind = t.to_string();

        // if there are brackets, get ready to go into slice/array mode and recursively create the type
        if t.matches('[').count() != 0 {
            // Note internalType can be empty here.
            let mut sub_internal = internal_type;
            if let Some(i) = internal_type.rfind('[') {
                sub_internal = &internal_type[..i];
            }
            // recursively embed the type
            let i = t.rfind('[').unwrap();
            let embedded = Type::new(&t[..i], sub_internal, components)?;
            // grab the last cell and create a type from there
            let sliced = &t[i..];
            // grab the slice size with regexp [0-9]+
            let mut intz: Vec<&str> = Vec::new();
            let sb = sliced.as_bytes();
            let mut k = 0;
            while k < sb.len() {
                if sb[k].is_ascii_digit() {
                    let s = k;
                    while k < sb.len() && sb[k].is_ascii_digit() {
                        k += 1;
                    }
                    intz.push(&sliced[s..k]);
                } else {
                    k += 1;
                }
            }
            if intz.is_empty() {
                // is a slice
                typ.t = TypeKind::Slice;
                typ.string_kind = format!("{}{}", embedded.string_kind, sliced);
                typ.elem = Some(Box::new(embedded));
            } else if intz.len() == 1 {
                // is an array
                typ.t = TypeKind::Array;
                typ.size = go_atoi(intz[0]).map_err(|e| AbiError::new(format!("abi: error parsing variable size: {}", e)))? as usize;
                typ.string_kind = format!("{}{}", embedded.string_kind, sliced);
                typ.elem = Some(Box::new(embedded));
            } else {
                return Err(AbiError::new("invalid formatting of array type"));
            }
            return Ok(typ);
        }
        // parse the type and size of the abi-type.
        let (whole, var_type, size_part, size_digits) = match type_regex(t) {
            Some(m) => m,
            None => return Err(AbiError::new(format!("invalid type '{}'", t))),
        };
        // varSize is the size of the variable
        let mut var_size: i64 = 0;
        if !size_digits.is_empty() {
            var_size = go_atoi(&size_part).map_err(|e| AbiError::new(format!("abi: error parsing variable size: {}", e)))?;
        } else if whole == "uint" || whole == "int" {
            // this should fail because it means that there's something wrong with the abi type
            // (the compiler should always format it to the size...always)
            return Err(AbiError::new(format!("unsupported arg type: {}", t)));
        }
        let var_size_u = var_size as usize;
        // varType is the parsed abi type
        match var_type.as_str() {
            "int" => {
                typ.size = var_size_u;
                typ.t = TypeKind::Int;
            }
            "uint" => {
                typ.size = var_size_u;
                typ.t = TypeKind::Uint;
            }
            "bool" => typ.t = TypeKind::Bool,
            "address" => {
                typ.size = 20;
                typ.t = TypeKind::Address;
            }
            "string" => typ.t = TypeKind::String,
            "bytes" => {
                if var_size == 0 {
                    typ.t = TypeKind::Bytes;
                } else {
                    typ.t = TypeKind::FixedBytes;
                    typ.size = var_size_u;
                }
            }
            "tuple" => {
                let mut elems = Vec::new();
                let mut names = Vec::new();
                let mut expression = String::from("(");
                let mut overloaded: std::collections::HashSet<String> = std::collections::HashSet::new();
                for (idx, c) in components.iter().enumerate() {
                    let c_type = Type::new(&c.type_, &c.internal_type, &c.components)?;
                    let field_name = overloaded_arg_name(&c.name, &overloaded)?;
                    overloaded.insert(field_name);
                    names.push(c.name.clone());
                    expression.push_str(&c_type.string_kind);
                    elems.push(c_type);
                    if idx != components.len() - 1 {
                        expression.push(',');
                    }
                }
                expression.push(')');
                typ.tuple_elems = elems;
                typ.tuple_raw_names = names;
                typ.t = TypeKind::Tuple;
                typ.string_kind = expression;

                const STRUCT_PREFIX: &str = "struct ";
                // After solidity 0.5.10, a new field of abi "internalType" is introduced. From
                // that we can obtain the struct name user defined in the source code.
                if !internal_type.is_empty() && internal_type.starts_with(STRUCT_PREFIX) {
                    // Foo.Bar type definition is not allowed in golang, convert the format to FooBar
                    typ.tuple_raw_name = internal_type[STRUCT_PREFIX.len()..].replace('.', "");
                }
            }
            "function" => {
                typ.t = TypeKind::Function;
                typ.size = 24;
            }
            _ => return Err(AbiError::new(format!("unsupported arg type: {}", t))),
        }
        Ok(typ)
    }

    /// Go `Type.String`.
    pub fn string(&self) -> &str {
        &self.string_kind
    }

    /// Go `requiresLengthPrefix`.
    pub fn requires_length_prefix(&self) -> bool {
        matches!(self.t, TypeKind::String | TypeKind::Bytes | TypeKind::Slice)
    }

    /// Go `isDynamicType`.
    pub fn is_dynamic(&self) -> bool {
        if self.t == TypeKind::Tuple {
            return self.tuple_elems.iter().any(|e| e.is_dynamic());
        }
        matches!(self.t, TypeKind::String | TypeKind::Bytes | TypeKind::Slice) || (self.t == TypeKind::Array && self.elem.as_ref().unwrap().is_dynamic())
    }

    /// Go `getTypeSize`.
    pub fn type_size(&self) -> usize {
        if self.t == TypeKind::Array && !self.elem.as_ref().unwrap().is_dynamic() {
            let e = self.elem.as_ref().unwrap();
            // Recursively calculate type size if it is a nested array
            if e.t == TypeKind::Array || e.t == TypeKind::Tuple {
                return self.size * e.type_size();
            }
            return self.size * 32;
        } else if self.t == TypeKind::Tuple && !self.is_dynamic() {
            return self.tuple_elems.iter().map(|e| e.type_size()).sum();
        }
        32
    }
}

impl std::fmt::Display for Type {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.string_kind)
    }
}

/// Go `overloadedArgName`.
fn overloaded_arg_name(raw_name: &str, names: &std::collections::HashSet<String>) -> Result<String, AbiError> {
    let mut field_name = super::to_camel_case(raw_name);
    if field_name.is_empty() {
        return Err(AbiError::new("abi: purely anonymous or underscored field is not supported"));
    }
    // Handle overloaded fieldNames
    let mut idx = 0;
    while names.contains(&field_name) {
        field_name = format!("{}{}", super::to_camel_case(raw_name), idx);
        idx += 1;
    }
    Ok(field_name)
}
