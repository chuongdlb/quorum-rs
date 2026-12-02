//! The pieces of Go `encoding/asn1` the smartcard wallet relies on: parsing the handful of
//! tagged structures the Keycard applet returns, and marshalling the key-load payload.
//! Error texts follow Go's `SyntaxError`/`StructuralError` where the case is simple; the
//! "tags don't match" detail is approximated.

use num_bigint::BigInt;

const CLASS_UNIVERSAL: u8 = 0;
const CLASS_CONTEXT: u8 = 2;
const TAG_BOOLEAN: u32 = 1;
const TAG_INTEGER: u32 = 2;
const TAG_SEQUENCE: u32 = 16;

#[derive(Debug, Clone)]
pub(crate) struct Tlv<'a> {
    pub class: u8,
    pub compound: bool,
    pub tag: u32,
    pub content: &'a [u8],
}

#[derive(Debug, Clone, Copy)]
struct Hdr {
    class: u8,
    compound: bool,
    tag: u32,
    length: usize,
}

fn syntax<T>(m: &str) -> Result<T, String> {
    Err(format!("asn1: syntax error: {}", m))
}

fn structural<T>(m: &str) -> Result<T, String> {
    Err(format!("asn1: structure error: {}", m))
}

/// Go `parseBase128Int`.
fn parse_base128(data: &[u8], mut off: usize) -> Result<(u32, usize), String> {
    let mut ret: i64 = 0;
    let mut shifted = 0;
    loop {
        if off >= data.len() {
            return syntax("truncated base 128 integer");
        }
        let b = data[off];
        if shifted == 4 {
            return structural("base 128 integer too large");
        }
        ret <<= 7;
        ret |= (b & 0x7f) as i64;
        off += 1;
        if shifted == 0 && b == 0x80 {
            return syntax("integer is not minimally encoded");
        }
        shifted += 1;
        if b & 0x80 == 0 {
            if ret > i32::MAX as i64 {
                return structural("base 128 integer too large");
            }
            return Ok((ret as u32, off));
        }
    }
}

/// Go `parseTagAndLength`: returns the header and the offset after it. It does not check
/// that the content is present.
fn parse_header(data: &[u8], mut off: usize) -> Result<(Hdr, usize), String> {
    if off >= data.len() {
        return Err("asn1: internal error in parseTagAndLength".into());
    }
    let b = data[off];
    off += 1;
    let class = b >> 6;
    let compound = b & 0x20 != 0;
    let mut tag = (b & 0x1f) as u32;
    if tag == 0x1f {
        let (t, o) = parse_base128(data, off)?;
        tag = t;
        off = o;
        // Tags should be encoded in minimal form.
        if tag < 0x1f {
            return syntax("non-minimal tag");
        }
    }
    if off >= data.len() {
        return syntax("truncated tag or length");
    }
    let lb = data[off];
    off += 1;
    let length: usize;
    if lb & 0x80 == 0 {
        length = lb as usize;
    } else {
        let num = (lb & 0x7f) as usize;
        if num == 0 {
            return syntax("indefinite length found (not DER)");
        }
        let mut l: usize = 0;
        for _ in 0..num {
            if off >= data.len() {
                return syntax("truncated tag or length");
            }
            let b = data[off];
            off += 1;
            if l >= (1 << 23) {
                // We can't shift ret.length up without overflowing.
                return structural("length too large");
            }
            l = (l << 8) | b as usize;
            if l == 0 {
                // DER requires that lengths be minimal.
                return structural("superfluous leading zeros in length");
            }
        }
        // Short lengths must be encoded in short form.
        if l < 0x80 {
            return structural("non-minimal length");
        }
        length = l;
    }
    Ok((Hdr { class, compound, tag, length }, off))
}

/// What the field being parsed looks like to Go's reflection, used for the error text.
struct Field {
    class: u8,
    tag: u32,
    compound: bool,
    optional: bool,
    /// The `asn1:"tag:N"` parameter (Go prints the pointer to it in error texts).
    tagged: bool,
    type_name: &'static str,
}

const UNIVERSAL: u8 = CLASS_UNIVERSAL;

fn plain(tag: u32, compound: bool, type_name: &'static str) -> Field {
    Field { class: UNIVERSAL, tag, compound, optional: false, tagged: false, type_name }
}

fn tagged(class: u8, tag: u32, compound: bool, optional: bool, type_name: &'static str) -> Field {
    Field { class, tag, compound, optional, tagged: true, type_name }
}

/// Go `parseField` up to the content slice. `Ok(None)` is an absent optional field (the offset
/// is not advanced).
fn parse_field<'a>(data: &'a [u8], off: usize, f: &Field) -> Result<Option<(&'a [u8], usize)>, String> {
    // If we have run out of data, it may be that there are optional elements at the end.
    if off == data.len() {
        if f.optional {
            return Ok(None);
        }
        return syntax("sequence truncated");
    }
    let (h, after) = parse_header(data, off)?;
    if h.class != f.class || h.tag != f.tag || h.compound != f.compound {
        // Tags don't match. Again, it could be an optional element.
        if f.optional {
            return Ok(None);
        }
        let tagp = if f.tagged { "tag:0xc000000000" } else { "tag:<nil>" };
        return Err(format!(
            "asn1: structure error: tags don't match ({} vs {{class:{} tag:{} length:{} isCompound:{}}}) {{optional:{} explicit:false application:false private:false defaultValue:<nil> {} stringType:0 timeType:0 set:false omitEmpty:false}} {} @{}",
            f.tag, h.class, h.tag, h.length, h.compound, f.optional, tagp, f.type_name, after
        ));
    }
    // invalidLength
    if after.checked_add(h.length).map_or(true, |end| end > data.len()) {
        return syntax("data truncated");
    }
    Ok(Some((&data[after..after + h.length], after + h.length)))
}

fn required<'a>(data: &'a [u8], off: usize, f: &Field) -> Result<(&'a [u8], usize), String> {
    Ok(parse_field(data, off, f)?.expect("non-optional field"))
}

/// One DER element read with no tag expectation (used on well-formed inputs we produced).
pub(crate) fn read_tlv(data: &[u8]) -> Result<(Tlv<'_>, &[u8]), String> {
    if data.is_empty() {
        return syntax("sequence truncated");
    }
    let (h, after) = parse_header(data, 0)?;
    if after.checked_add(h.length).map_or(true, |end| end > data.len()) {
        return syntax("data truncated");
    }
    Ok((Tlv { class: h.class, compound: h.compound, tag: h.tag, content: &data[after..after + h.length] }, &data[after + h.length..]))
}

/// Go `parseInt64`/`parseInt32` for the Go `int` fields (minimal two's complement).
fn parse_int(content: &[u8]) -> Result<i64, String> {
    if content.is_empty() {
        return structural("empty integer");
    }
    if content.len() > 1 && ((content[0] == 0 && content[1] & 0x80 == 0) || (content[0] == 0xff && content[1] & 0x80 != 0)) {
        return structural("integer not minimally-encoded");
    }
    if content.len() > 8 {
        return structural("integer too large");
    }
    let mut v: i64 = 0;
    for b in content {
        v = (v << 8) | *b as i64;
    }
    // sign extend
    let shift = 64 - 8 * content.len() as u32;
    Ok((v << shift) >> shift)
}

fn parse_big(content: &[u8]) -> Result<BigInt, String> {
    if content.is_empty() {
        return structural("empty integer");
    }
    if content.len() > 1 && ((content[0] == 0 && content[1] & 0x80 == 0) || (content[0] == 0xff && content[1] & 0x80 != 0)) {
        return structural("integer not minimally-encoded");
    }
    Ok(BigInt::from_signed_bytes_be(content))
}

/// `applicationInfo` with `UnmarshalWithParams(.., "tag:4")`.
#[allow(dead_code)]
pub(crate) struct ApplicationInfo {
    pub instance_uid: Vec<u8>,
    pub public_key: Vec<u8>,
}

/// The top-level `parseField` of a struct with a `tag:N` parameter.
fn outer<'a>(data: &'a [u8], tag: u32, type_name: &'static str) -> Result<&'a [u8], String> {
    Ok(required(data, 0, &tagged(CLASS_CONTEXT, tag, true, false, type_name))?.0)
}

pub(crate) fn parse_application_info(data: &[u8]) -> Result<ApplicationInfo, String> {
    let inner = outer(data, 4, "applicationInfo")?;
    let (uid, off) = required(inner, 0, &tagged(CLASS_CONTEXT, 15, false, false, ""))?;
    let (pk, _) = required(inner, off, &tagged(CLASS_CONTEXT, 0, false, false, ""))?;
    Ok(ApplicationInfo { instance_uid: uid.to_vec(), public_key: pk.to_vec() })
}

/// `walletStatus` with `"tag:3"`.
pub(crate) struct WalletStatus {
    pub pin_retry_count: i64,
    pub puk_retry_count: i64,
    pub initialized: bool,
}

pub(crate) fn parse_wallet_status(data: &[u8]) -> Result<WalletStatus, String> {
    let inner = outer(data, 3, "walletStatus")?;
    let (pin, off) = required(inner, 0, &plain(TAG_INTEGER, false, "int"))?;
    let pin = parse_int(pin)?;
    let (puk, off) = required(inner, off, &plain(TAG_INTEGER, false, "int"))?;
    let puk = parse_int(puk)?;
    let (init, _) = required(inner, off, &plain(TAG_BOOLEAN, false, "bool"))?;
    let initialized = match init {
        [0] => false,
        [0xff] => true,
        _ => return syntax("invalid boolean"),
    };
    Ok(WalletStatus { pin_retry_count: pin, puk_retry_count: puk, initialized })
}

/// `signatureData` with `"tag:0"`: `[0] publicKey, SEQUENCE { R, S }`.
pub(crate) struct SignatureData {
    pub public_key: Vec<u8>,
    pub r: BigInt,
    pub s: BigInt,
}

pub(crate) fn parse_signature_data(data: &[u8]) -> Result<SignatureData, String> {
    let inner = outer(data, 0, "signatureData")?;
    let (pk, off) = required(inner, 0, &tagged(CLASS_CONTEXT, 0, false, false, ""))?;
    let (seq, _) = required(inner, off, &plain(TAG_SEQUENCE, true, ""))?;
    let (r, off) = required(seq, 0, &plain(TAG_INTEGER, false, ""))?;
    let r = parse_big(r)?;
    let (s, _) = required(seq, off, &plain(TAG_INTEGER, false, ""))?;
    let s = parse_big(s)?;
    Ok(SignatureData { public_key: pk.to_vec(), r, s })
}

/// `keyExport` with `"tag:1"`: `[0] publicKey, [1] privateKey OPTIONAL`.
pub(crate) fn parse_key_export_public(data: &[u8]) -> Result<Vec<u8>, String> {
    let inner = outer(data, 1, "keyExport")?;
    let (pk, off) = required(inner, 0, &tagged(CLASS_CONTEXT, 0, false, false, ""))?;
    // The optional PrivateKey field is parsed too, so a malformed element is an error.
    parse_field(inner, off, &tagged(CLASS_CONTEXT, 1, false, true, ""))?;
    Ok(pk.to_vec())
}

pub(crate) fn put_len_for_test(out: &mut Vec<u8>, n: usize) {
    put_len(out, n)
}

fn put_len(out: &mut Vec<u8>, n: usize) {
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let b = (n as u64).to_be_bytes();
        let first = b.iter().position(|x| *x != 0).unwrap();
        out.push(0x80 | (8 - first) as u8);
        out.extend_from_slice(&b[first..]);
    }
}

/// Go `asn1.Marshal(initializeData{...})` with the first byte later replaced by 0xA1:
/// `SEQUENCE { [0] pub, [1] priv, [2] chain }`.
pub(crate) fn marshal_initialize_data(public_key: &[u8], private_key: &[u8], chain_code: &[u8]) -> Vec<u8> {
    let mut body = vec![];
    for (tag, v) in [(0x80u8, public_key), (0x81, private_key), (0x82, chain_code)] {
        body.push(tag);
        put_len(&mut body, v.len());
        body.extend_from_slice(v);
    }
    let mut out = vec![0x30];
    put_len(&mut out, body.len());
    out.extend(body);
    out
}
