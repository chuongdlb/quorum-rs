//! Port of `accounts/abi/pack.go` and the packing half of `type.go`.

use super::{AbiError, Type, TypeKind, Value};
use num_bigint::{BigInt, Sign};
use num_traits::Zero;

/// Go `math.U256Bytes`: the 32 byte big-endian two's complement of `n` modulo 2^256.
pub fn u256_bytes(n: &BigInt) -> Vec<u8> {
    let modulus = BigInt::from(1) << 256;
    let mut r: BigInt = n % &modulus;
    if r.sign() == Sign::Minus {
        r += &modulus;
    }
    if r.is_zero() {
        return vec![0u8; 32];
    }
    let (_, bytes) = r.to_bytes_be();
    let mut out = vec![0u8; 32 - bytes.len()];
    out.extend_from_slice(&bytes);
    out
}

/// Go `packNum(reflect.ValueOf(int))`.
pub fn pack_usize(n: usize) -> Vec<u8> {
    u256_bytes(&BigInt::from(n))
}

fn right_pad(b: &[u8], n: usize) -> Vec<u8> {
    let mut v = b.to_vec();
    if v.len() < n {
        v.resize(n, 0);
    }
    v
}

fn left_pad(b: &[u8], n: usize) -> Vec<u8> {
    if b.len() >= n {
        return b.to_vec();
    }
    let mut v = vec![0u8; n - b.len()];
    v.extend_from_slice(b);
    v
}

/// Go `packBytesSlice`: packs the given bytes as [L, V].
fn pack_bytes_slice(bytes: &[u8], l: usize) -> Vec<u8> {
    let mut out = pack_usize(l);
    out.extend(right_pad(bytes, l.div_ceil(32) * 32));
    out
}

/// The Go reflect kind name of the Go type behind an ABI type (`Type.GetType().Kind()`).
pub fn go_kind(t: &Type) -> String {
    match t.t {
        TypeKind::Int | TypeKind::Uint => {
            let u = t.t == TypeKind::Uint;
            match t.size {
                8 | 16 | 32 | 64 => format!("{}int{}", if u { "u" } else { "" }, t.size),
                _ => "ptr".into(),
            }
        }
        TypeKind::Bool => "bool".into(),
        TypeKind::String => "string".into(),
        TypeKind::Slice | TypeKind::Bytes => "slice".into(),
        TypeKind::Array | TypeKind::Address | TypeKind::FixedBytes | TypeKind::Hash | TypeKind::FixedPoint | TypeKind::Function => "array".into(),
        TypeKind::Tuple => "struct".into(),
    }
}

fn type_err(expected: impl std::fmt::Display, got: impl std::fmt::Display) -> AbiError {
    AbiError::new(format!("abi: cannot use {} as type {} as argument", got, expected))
}

fn format_slice_string(kind: &str, size: Option<usize>) -> String {
    match size {
        None => format!("[]{}", kind),
        Some(n) => format!("[{}]{}", n, kind),
    }
}

fn int_fits(t: &Type, v: &BigInt) -> bool {
    match (t.t, t.size) {
        (TypeKind::Int, 8 | 16 | 32 | 64) => {
            let lim = BigInt::from(1) << (t.size - 1);
            *v >= -lim.clone() && *v < lim
        }
        (TypeKind::Uint, 8 | 16 | 32 | 64) => *v >= BigInt::zero() && *v < (BigInt::from(1) << t.size),
        _ => true,
    }
}

fn elems_of(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Slice(x) | Value::Array(x) => Some(x.clone()),
        // []byte / [N]byte values for arrays/slices of uint8
        Value::Bytes(b) | Value::FixedBytes(b) => Some(b.iter().map(|x| Value::uint(*x as u64)).collect()),
        _ => None,
    }
}

fn value_elem_kind(v: &Value) -> String {
    match v {
        Value::Bytes(_) | Value::FixedBytes(_) => "uint8".into(),
        Value::Slice(x) | Value::Array(x) => x.first().map(|e| e.kind_name().to_string()).unwrap_or_else(|| "interface".into()),
        _ => "invalid".into(),
    }
}

/// Go `sliceTypeCheck`.
fn slice_type_check(t: &Type, val: &Value) -> Result<(), AbiError> {
    let elems = match elems_of(val) {
        Some(e) => e,
        None => return Err(type_err(format_slice_string(&go_kind(t.elem.as_ref().unwrap()), if t.t == TypeKind::Array { Some(t.size) } else { None }), val.kind_name())),
    };
    let elem = t.elem.as_ref().unwrap();
    if t.t == TypeKind::Array && elems.len() != t.size {
        return Err(type_err(format_slice_string(&go_kind(elem), Some(t.size)), format_slice_string(&value_elem_kind(val), Some(elems.len()))));
    }
    if (elem.t == TypeKind::Slice || elem.t == TypeKind::Array) && !elems.is_empty() {
        return slice_type_check(elem, &elems[0]);
    }
    Ok(())
}

/// Go `typeCheck`.
fn type_check(t: &Type, value: &Value) -> Result<(), AbiError> {
    if t.t == TypeKind::Slice || t.t == TypeKind::Array {
        return slice_type_check(t, value);
    }
    let ok = match (t.t, value) {
        (TypeKind::Int, Value::Int(v)) | (TypeKind::Uint, Value::Uint(v)) => {
            if int_fits(t, v) {
                true
            } else {
                return Err(type_err(go_kind(t), "ptr"));
            }
        }
        // 256 bit style numbers are *big.Int in Go regardless of signedness
        (TypeKind::Int, Value::Uint(v)) | (TypeKind::Uint, Value::Int(v)) if !matches!(t.size, 8 | 16 | 32 | 64) => {
            let _ = v;
            true
        }
        (TypeKind::Bool, Value::Bool(_)) => true,
        (TypeKind::String, Value::String(_)) => true,
        (TypeKind::Bytes, Value::Bytes(_)) => true,
        (TypeKind::Address, Value::Address(_)) => true,
        (TypeKind::Hash, Value::Hash(_)) => true,
        (TypeKind::Address, Value::FixedBytes(_)) | (TypeKind::Hash, Value::FixedBytes(_)) => true,
        (TypeKind::FixedBytes, Value::FixedBytes(b)) => {
            if t.size != b.len() {
                return Err(type_err(format!("[{}]uint8", t.size), format!("[{}]uint8", b.len())));
            }
            true
        }
        (TypeKind::Function, Value::Function(_)) => true,
        (TypeKind::Tuple, Value::Tuple(_)) => true,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(type_err(go_kind(t), value.kind_name()))
    }
}

impl Type {
    /// Go `Type.pack`.
    pub fn pack(&self, v: &Value) -> Result<Vec<u8>, AbiError> {
        type_check(self, v)?;
        match self.t {
            TypeKind::Slice | TypeKind::Array => {
                let elems = elems_of(v).unwrap();
                let elem_t = self.elem.as_ref().unwrap();
                let mut ret = Vec::new();
                if self.requires_length_prefix() {
                    // append length
                    ret.extend(pack_usize(elems.len()));
                }
                // calculate offset if any
                let mut offset = 0usize;
                let offset_req = elem_t.is_dynamic();
                if offset_req {
                    offset = elem_t.type_size() * elems.len();
                }
                let mut tail = Vec::new();
                for e in &elems {
                    let val = elem_t.pack(e)?;
                    if !offset_req {
                        ret.extend(val);
                        continue;
                    }
                    ret.extend(pack_usize(offset));
                    offset += val.len();
                    tail.extend(val);
                }
                ret.extend(tail);
                Ok(ret)
            }
            TypeKind::Tuple => {
                // (T1,...,Tk) for k >= 0 and any types T1, ..., Tk
                // enc(X) = head(X(1)) ... head(X(k)) tail(X(1)) ... tail(X(k))
                let fields = match v {
                    Value::Tuple(f) => f,
                    _ => unreachable!(),
                };
                // Calculate prefix occupied size.
                let mut offset: usize = self.tuple_elems.iter().map(|e| e.type_size()).sum();
                let (mut ret, mut tail) = (Vec::new(), Vec::new());
                for (i, elem) in self.tuple_elems.iter().enumerate() {
                    let field = fields.get(i).ok_or_else(|| AbiError::new(format!("field {} for tuple not found in the given struct", self.tuple_raw_names[i])))?;
                    let val = elem.pack(field)?;
                    if elem.is_dynamic() {
                        ret.extend(pack_usize(offset));
                        offset += val.len();
                        tail.extend(val);
                    } else {
                        ret.extend(val);
                    }
                }
                ret.extend(tail);
                Ok(ret)
            }
            _ => pack_element(self, v),
        }
    }
}

/// Go `packElement`.
fn pack_element(t: &Type, v: &Value) -> Result<Vec<u8>, AbiError> {
    match (t.t, v) {
        (TypeKind::Int | TypeKind::Uint, Value::Int(n) | Value::Uint(n)) => Ok(u256_bytes(n)),
        (TypeKind::String, Value::String(s)) => Ok(pack_bytes_slice(s.as_bytes(), s.len())),
        (TypeKind::Address, Value::Address(a)) => Ok(left_pad(&a.0, 32)),
        (TypeKind::Address, Value::FixedBytes(b)) => Ok(left_pad(b, 32)),
        (TypeKind::Bool, Value::Bool(b)) => Ok(u256_bytes(&BigInt::from(*b as u8))),
        (TypeKind::Bytes, Value::Bytes(b)) => Ok(pack_bytes_slice(b, b.len())),
        (TypeKind::FixedBytes, Value::FixedBytes(b)) => Ok(right_pad(b, 32)),
        (TypeKind::Function, Value::Function(b)) => Ok(right_pad(b, 32)),
        (TypeKind::Hash, Value::Hash(h)) => Ok(right_pad(&h.0, 32)),
        (TypeKind::Hash, Value::FixedBytes(b)) => Ok(right_pad(b, 32)),
        _ => Err(AbiError::new(format!("Could not pack element, unknown type: {}", t.t as u8))),
    }
}
