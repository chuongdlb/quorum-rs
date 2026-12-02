//! Port of `accounts/abi/unpack.go`.

use super::{AbiError, Type, TypeKind, Value};
use num_bigint::BigInt;
use quorum_common::{Address, Hash};

/// `MaxUint256` of the Go package.
pub fn max_uint256() -> BigInt {
    (BigInt::from(1) << 256) - 1
}

/// `MaxInt256` of the Go package.
pub fn max_int256() -> BigInt {
    (BigInt::from(1) << 255) - 1
}

/// Go `ReadInteger`: reads the integer based on its kind.
pub fn read_integer(typ: &Type, b: &[u8]) -> Value {
    let n = b.len();
    if typ.t == TypeKind::Uint {
        return Value::Uint(match typ.size {
            8 => BigInt::from(b[n - 1]),
            16 => BigInt::from(u16::from_be_bytes(b[n - 2..].try_into().unwrap())),
            32 => BigInt::from(u32::from_be_bytes(b[n - 4..].try_into().unwrap())),
            64 => BigInt::from(u64::from_be_bytes(b[n - 8..].try_into().unwrap())),
            // the only case left for unsigned integer is uint256.
            _ => BigInt::from_bytes_be(num_bigint::Sign::Plus, b),
        });
    }
    Value::Int(match typ.size {
        8 => BigInt::from(b[n - 1] as i8),
        16 => BigInt::from(u16::from_be_bytes(b[n - 2..].try_into().unwrap()) as i16),
        32 => BigInt::from(u32::from_be_bytes(b[n - 4..].try_into().unwrap()) as i32),
        64 => BigInt::from(u64::from_be_bytes(b[n - 8..].try_into().unwrap()) as i64),
        _ => {
            // the only case left for integer is int256. On EVM, if the returned number > max
            // int256, it is negative: a number is > max int256 if the bit at position 255 is set.
            let ret = BigInt::from_bytes_be(num_bigint::Sign::Plus, b);
            if ret.bit(255) {
                ret - (BigInt::from(1) << 256)
            } else {
                ret
            }
        }
    })
}

fn read_bool(word: &[u8]) -> Result<bool, AbiError> {
    for b in &word[..31] {
        if *b != 0 {
            return Err(err_bad_bool());
        }
    }
    match word[31] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(err_bad_bool()),
    }
}

fn err_bad_bool() -> AbiError {
    AbiError::new("abi: improperly encoded boolean value")
}

/// Go `readFunctionType`.
fn read_function_type(t: &Type, word: &[u8]) -> Result<[u8; 24], AbiError> {
    if t.t != TypeKind::Function {
        return Err(AbiError::new("abi: invalid type in call to make function type byte array"));
    }
    if u64::from_be_bytes(word[24..32].try_into().unwrap()) != 0 {
        return Err(AbiError::new(format!("abi: got improperly encoded function type, got {}", go_byte_slice(word))));
    }
    let mut out = [0u8; 24];
    out.copy_from_slice(&word[..24]);
    Ok(out)
}

/// `fmt` of a `[]byte` with `%v`.
pub fn go_byte_slice(b: &[u8]) -> String {
    format!("[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(" "))
}

/// Go `ReadFixedBytes`.
pub fn read_fixed_bytes(t: &Type, word: &[u8]) -> Result<Value, AbiError> {
    if t.t != TypeKind::FixedBytes {
        return Err(AbiError::new("abi: invalid type in call to make fixed byte array"));
    }
    if t.size > word.len() {
        return Err(AbiError::new(format!("abi: invalid fixed bytes size {}", t.size)));
    }
    Ok(Value::FixedBytes(word[..t.size].to_vec()))
}

/// Go `forEachUnpack`: iteratively unpack elements.
fn for_each_unpack(t: &Type, output: &[u8], start: usize, size: i64) -> Result<Value, AbiError> {
    if size < 0 {
        return Err(AbiError::new(format!("cannot marshal input to array, size is negative ({})", size)));
    }
    let size = size as usize;
    if start.saturating_add(32usize.saturating_mul(size)) > output.len() {
        return Err(AbiError::new(format!("abi: cannot marshal in to go array: offset {} would go over slice boundary (len={})", output.len(), start.saturating_add(32usize.saturating_mul(size)))));
    }
    if t.t != TypeKind::Slice && t.t != TypeKind::Array {
        return Err(AbiError::new("abi: invalid type in array/slice unpacking stage"));
    }
    let elem = t.elem.as_ref().unwrap();
    // Arrays have packed elements, resulting in longer unpack steps. Slices have just 32 bytes
    // per element (pointing to the contents).
    let elem_size = elem.type_size();
    let mut items = Vec::with_capacity(size);
    let (mut i, mut j) = (start, 0);
    while j < size {
        items.push(to_go_type(i, elem, output)?);
        i += elem_size;
        j += 1;
    }
    Ok(if t.t == TypeKind::Slice { Value::Slice(items) } else { Value::Array(items) })
}

fn for_tuple_unpack(t: &Type, output: &[u8]) -> Result<Value, AbiError> {
    let mut retval = Vec::with_capacity(t.tuple_elems.len());
    let mut virtual_args = 0usize;
    for (index, elem) in t.tuple_elems.iter().enumerate() {
        let marshalled = to_go_type((index + virtual_args) * 32, elem, output);
        if elem.t == TypeKind::Array && !elem.is_dynamic() {
            // static arrays are coded inline, count the 'virtual' arguments
            virtual_args += elem.type_size() / 32 - 1;
        } else if elem.t == TypeKind::Tuple && !elem.is_dynamic() {
            // a static tuple is coded like its members
            virtual_args += elem.type_size() / 32 - 1;
        }
        retval.push(marshalled?);
    }
    Ok(Value::Tuple(retval))
}

/// Go `toGoType`: parses the output bytes and recursively assigns the value of these bytes.
pub fn to_go_type(index: usize, t: &Type, output: &[u8]) -> Result<Value, AbiError> {
    if index + 32 > output.len() {
        return Err(AbiError::new(format!("abi: cannot marshal in to go type: length insufficient {} require {}", output.len(), index + 32)));
    }
    let (mut begin, mut length) = (0usize, 0usize);
    let mut return_output: &[u8] = &[];
    // if we require a length prefix, find the beginning word and size returned.
    if t.requires_length_prefix() {
        let (b, l) = length_prefix_points_to(index, output)?;
        begin = b;
        length = l;
    } else {
        return_output = &output[index..index + 32];
    }
    match t.t {
        TypeKind::Tuple => {
            if t.is_dynamic() {
                let begin = tuple_points_to(index, output)?;
                return for_tuple_unpack(t, &output[begin..]);
            }
            for_tuple_unpack(t, &output[index..])
        }
        TypeKind::Slice => for_each_unpack(t, &output[begin..], 0, length as i64),
        TypeKind::Array => {
            if t.elem.as_ref().unwrap().is_dynamic() {
                let offset = u64::from_be_bytes(return_output[return_output.len() - 8..].try_into().unwrap());
                if offset > output.len() as u64 {
                    return Err(AbiError::new(format!("abi: toGoType offset greater than output length: offset: {}, len(output): {}", offset, output.len())));
                }
                return for_each_unpack(t, &output[offset as usize..], 0, t.size as i64);
            }
            for_each_unpack(t, &output[index..], 0, t.size as i64)
        }
        TypeKind::String => Ok(Value::String(String::from_utf8_lossy(&output[begin..begin + length]).into_owned())),
        TypeKind::Int | TypeKind::Uint => Ok(read_integer(t, return_output)),
        TypeKind::Bool => Ok(Value::Bool(read_bool(return_output)?)),
        TypeKind::Address => Ok(Value::Address(Address::from_slice(return_output))),
        TypeKind::Hash => Ok(Value::Hash(Hash::from_slice(return_output))),
        TypeKind::Bytes => Ok(Value::Bytes(output[begin..begin + length].to_vec())),
        TypeKind::FixedBytes => read_fixed_bytes(t, return_output),
        TypeKind::Function => Ok(Value::Function(read_function_type(t, return_output)?)),
        TypeKind::FixedPoint => Err(AbiError::new(format!("abi: unknown type {}", t.t as u8))),
    }
}

/// Go `lengthPrefixPointsTo`: interprets a 32 byte slice as an offset and then determines which
/// indices to look to decode the type.
fn length_prefix_points_to(index: usize, output: &[u8]) -> Result<(usize, usize), AbiError> {
    let big_offset_end: BigInt = BigInt::from_bytes_be(num_bigint::Sign::Plus, &output[index..index + 32]) + BigInt::from(32);
    let output_length = BigInt::from(output.len());
    if big_offset_end > output_length {
        return Err(AbiError::new(format!("abi: cannot marshal in to go slice: offset {} would go over slice boundary (len={})", big_offset_end, output_length)));
    }
    if big_offset_end.bits() > 63 {
        return Err(AbiError::new(format!("abi offset larger than int64: {}", big_offset_end)));
    }
    let offset_end = u64::try_from(&big_offset_end).unwrap() as usize;
    let length_big = BigInt::from_bytes_be(num_bigint::Sign::Plus, &output[offset_end - 32..offset_end]);
    let total_size = &big_offset_end + &length_big;
    if total_size.bits() > 63 {
        return Err(AbiError::new(format!("abi: length larger than int64: {}", total_size)));
    }
    if total_size > output_length {
        return Err(AbiError::new(format!("abi: cannot marshal in to go type: length insufficient {} require {}", output_length, total_size)));
    }
    Ok((offset_end, u64::try_from(&length_big).unwrap() as usize))
}

/// Go `tuplePointsTo`: resolves the location reference for dynamic tuple.
fn tuple_points_to(index: usize, output: &[u8]) -> Result<usize, AbiError> {
    let offset = BigInt::from_bytes_be(num_bigint::Sign::Plus, &output[index..index + 32]);
    let output_len = BigInt::from(output.len());
    if offset > output_len {
        return Err(AbiError::new(format!("abi: cannot marshal in to go slice: offset {} would go over slice boundary (len={})", offset, output_len)));
    }
    if offset.bits() > 63 {
        return Err(AbiError::new(format!("abi offset larger than int64: {}", offset)));
    }
    Ok(u64::try_from(&offset).unwrap() as usize)
}
