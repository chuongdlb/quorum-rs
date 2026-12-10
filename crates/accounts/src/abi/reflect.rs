//! The part of `accounts/abi/reflect.go` that survives without Go reflection: mapping ABI
//! argument names to destination struct fields and the copy of unpacked values into a destination.

use super::argument::{ArgumentsExt, Arguments};
use super::{to_camel_case, AbiError, Argument, Value};

/// A destination struct field: its Go name and the `abi:"..."` tag if present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructField {
    pub name: String,
    pub abi_tag: Option<String>,
}

impl StructField {
    pub fn new(name: &str) -> StructField {
        StructField { name: name.into(), abi_tag: None }
    }

    pub fn tagged(name: &str, tag: &str) -> StructField {
        StructField { name: name.into(), abi_tag: Some(tag.into()) }
    }
}

/// A copy destination (what `UnpackIntoInterface` takes a pointer to in Go).
#[derive(Clone, Debug, PartialEq)]
pub enum Dest {
    /// a struct: the field declarations and their current values
    Struct(Vec<(StructField, Option<Value>)>),
    /// a slice or array destination with the given capacity (slices grow to fit)
    List(Vec<Option<Value>>),
    /// any other single value
    Single(Option<Value>),
}

impl Dest {
    pub fn new_struct(fields: Vec<StructField>) -> Dest {
        Dest::Struct(fields.into_iter().map(|f| (f, None)).collect())
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        match self {
            Dest::Struct(fs) => fs.iter().find(|(f, _)| f.name == name).and_then(|(_, v)| v.as_ref()),
            _ => None,
        }
    }
}

/// Go `mapArgNamesToStructFields`.
pub fn map_arg_names_to_struct_fields(arg_names: &[String], fields: &[StructField]) -> Result<std::collections::HashMap<String, String>, AbiError> {
    use std::collections::HashMap;
    let mut abi2struct: HashMap<String, String> = HashMap::new();
    let mut struct2abi: HashMap<String, String> = HashMap::new();
    let has_field = |n: &str| fields.iter().any(|f| f.name == n);

    // first round ~~~
    for f in fields {
        // skip private struct fields.
        if f.name[..1] != f.name[..1].to_uppercase() {
            continue;
        }
        // skip fields that have no abi:"" tag.
        let tag_name = match &f.abi_tag {
            Some(t) => t,
            None => continue,
        };
        // check if tag is empty.
        if tag_name.is_empty() {
            return Err(AbiError::new(format!("struct: abi tag in '{}' is empty", f.name)));
        }
        // check which argument field matches with the abi tag.
        let mut found = false;
        for arg in arg_names {
            if arg == tag_name {
                if abi2struct.get(arg).map_or(false, |s| !s.is_empty()) {
                    // case 1: if the argument is already mapped, return an error
                    return Err(AbiError::new(format!("struct: abi tag in '{}' already mapped", f.name)));
                }
                // case 2: abi tag matches an argument; map it.
                abi2struct.insert(arg.clone(), f.name.clone());
                struct2abi.insert(f.name.clone(), arg.clone());
                found = true;
            }
        }
        // case 3: tag defined but not found in the abi
        if !found {
            return Err(AbiError::new(format!("struct: abi tag '{}' defined but not found in abi", tag_name)));
        }
    }

    // second round ~~~
    for arg_name in arg_names {
        let struct_field_name = to_camel_case(arg_name);
        if struct_field_name.is_empty() {
            return Err(AbiError::new("abi: purely underscored output cannot unpack to struct"));
        }
        // this abi has already been paired; skip it, unless there exists another, yet unassigned struct field with the same field name.
        if abi2struct.get(arg_name).map_or(false, |s| !s.is_empty()) {
            if abi2struct[arg_name] != struct_field_name && struct2abi.get(&struct_field_name).map_or(true, |s| s.is_empty()) && has_field(&struct_field_name) {
                return Err(AbiError::new(format!("abi: multiple variables maps to the same abi field '{}'", arg_name)));
            }
            continue;
        }
        // return an error if this struct field has already been paired.
        if struct2abi.get(&struct_field_name).map_or(false, |s| !s.is_empty()) {
            return Err(AbiError::new(format!("abi: multiple outputs mapping to the same struct field '{}'", struct_field_name)));
        }
        if has_field(&struct_field_name) {
            // pair them
            abi2struct.insert(arg_name.clone(), struct_field_name.clone());
            struct2abi.insert(struct_field_name, arg_name.clone());
        } else {
            // not paired, but annotate as used, to detect cases like abi: [{"name":"value"}, {"name":"_value"}]
            struct2abi.insert(struct_field_name, arg_name.clone());
        }
    }
    Ok(abi2struct)
}

/// Go `copyAtomic`.
pub fn copy_atomic(dst: &mut Dest, v: &Value) -> Result<(), AbiError> {
    match dst {
        // dst.Kind() == Struct && src.Kind() != Struct: set(dst.Field(0), src)
        Dest::Struct(fs) if !matches!(v, Value::Tuple(_)) => match fs.first_mut() {
            Some((_, slot)) => {
                *slot = Some(v.clone());
                Ok(())
            }
            None => Err(AbiError::new("abi: cannot unmarshal in to struct without fields")),
        },
        Dest::Struct(fs) => set_struct(fs, v),
        Dest::List(items) => match v {
            Value::Slice(src) | Value::Array(src) => {
                *items = src.iter().cloned().map(Some).collect();
                Ok(())
            }
            _ => Err(AbiError::new("abi: cannot unmarshal value in to list")),
        },
        Dest::Single(slot) => {
            *slot = Some(v.clone());
            Ok(())
        }
    }
}

fn set_struct(fs: &mut [(StructField, Option<Value>)], v: &Value) -> Result<(), AbiError> {
    if let Value::Tuple(src) = v {
        for (i, s) in src.iter().enumerate() {
            match fs.get_mut(i) {
                Some((_, slot)) => *slot = Some(s.clone()),
                None => return Err(AbiError::new(format!("Could not find src field: {:?} value: {:?} in destination", s.kind_name(), s))),
            }
        }
    }
    Ok(())
}

/// Go `copyTuple`: copies a batch of values from `values` to `dst`.
pub fn copy_tuple(args: &[Argument], dst: &mut Dest, values: &[Value]) -> Result<(), AbiError> {
    let non_indexed = args.non_indexed();
    match dst {
        Dest::Struct(fs) => {
            let arg_names: Vec<String> = non_indexed.iter().map(|a| a.name.clone()).collect();
            let fields: Vec<StructField> = fs.iter().map(|(f, _)| f.clone()).collect();
            let abi2struct = map_arg_names_to_struct_fields(&arg_names, &fields)?;
            for (i, arg) in non_indexed.iter().enumerate() {
                let fname = abi2struct.get(&arg.name).cloned().unwrap_or_default();
                match fs.iter_mut().find(|(f, _)| f.name == fname) {
                    Some((_, slot)) => *slot = Some(values[i].clone()),
                    None => return Err(AbiError::new(format!("abi: field {} can't be found in the given value", arg.name))),
                }
            }
            Ok(())
        }
        Dest::List(items) => {
            if items.len() < values.len() {
                return Err(AbiError::new(format!("abi: insufficient number of arguments for unpack, want {}, got {}", args.len(), items.len())));
            }
            for i in 0..non_indexed.len() {
                items[i] = Some(values[i].clone());
            }
            Ok(())
        }
        Dest::Single(_) => Err(AbiError::new("abi:[2] cannot unmarshal tuple in to value")),
    }
}

#[allow(dead_code)]
fn _unused(_: &Arguments) {}
