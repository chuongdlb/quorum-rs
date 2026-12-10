//! Port of `p2p/enr`: Ethereum Node Records (EIP-778).

mod entries;
pub use entries::*;

use quorum_rlp::{decode_bytes, Decodable, Encodable, RawValue, Stream};
use std::collections::HashMap;
use std::fmt;

/// Maximum encoded size of a node record in bytes.
pub const SIZE_LIMIT: usize = 300;

/// Errors of the record codec; `Display` is the Go error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    InvalidSig,
    NotSorted,
    DuplicateKey,
    IncompletePair,
    IncompleteList,
    TooBig,
    EncodeUnsigned,
    NotFound,
    Key(KeyError),
    /// Error text coming from the RLP decoder or an identity scheme.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidSig => f.write_str("invalid signature on node record"),
            Error::NotSorted => f.write_str("record key/value pairs are not sorted by key"),
            Error::DuplicateKey => f.write_str("record contains duplicate key"),
            Error::IncompletePair => f.write_str("record contains incomplete k/v pair"),
            Error::IncompleteList => f.write_str("record contains less than two list elements"),
            Error::TooBig => write!(f, "record bigger than {SIZE_LIMIT} bytes"),
            Error::EncodeUnsigned => f.write_str("can't encode unsigned record"),
            Error::NotFound => f.write_str("no such key in record"),
            Error::Key(k) => k.fmt(f),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<quorum_rlp::Error> for Error {
    fn from(e: quorum_rlp::Error) -> Self {
        Error::Other(e.to_string())
    }
}

/// Go `enr.KeyError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyError {
    pub key: String,
    /// `Error::NotFound` or a decoding error.
    pub err: Box<Error>,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self.err == Error::NotFound {
            write!(f, "missing ENR key {:?}", self.key)
        } else {
            write!(f, "ENR key {:?}: {}", self.key, self.err)
        }
    }
}

/// Go `enr.IsNotFound`.
pub fn is_not_found(err: &Error) -> bool {
    matches!(err, Error::Key(k) if *k.err == Error::NotFound)
}

/// A key/value pair that can be stored in a record (Go `enr.Entry`).
pub trait Entry {
    /// The ENR key.
    fn enr_key(&self) -> String;
    /// RLP encoding of the value.
    fn encode_value(&self) -> Result<Vec<u8>, String>;
    /// Decodes the value from its RLP encoding into `self`.
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String>;
}

/// Verifies signatures and derives node addresses (Go `enr.IdentityScheme`).
pub trait IdentityScheme {
    fn verify(&self, r: &Record, sig: &[u8]) -> Result<(), Error>;
    fn node_addr(&self, r: &Record) -> Option<Vec<u8>>;
}

/// Go `enr.SchemeMap`.
#[derive(Default)]
pub struct SchemeMap(pub HashMap<String, Box<dyn IdentityScheme + Send + Sync>>);

impl IdentityScheme for SchemeMap {
    fn verify(&self, r: &Record, sig: &[u8]) -> Result<(), Error> {
        SchemeMap::verify(self, r, sig)
    }
    fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        SchemeMap::node_addr(self, r)
    }
}

impl SchemeMap {
    pub fn verify(&self, r: &Record, sig: &[u8]) -> Result<(), Error> {
        match self.0.get(&r.identity_scheme()) {
            Some(s) => s.verify(r, sig),
            None => Err(Error::InvalidSig),
        }
    }
    pub fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        self.0.get(&r.identity_scheme())?.node_addr(r)
    }
}

/// An Ethereum node record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    seq: u64,
    signature: Option<Vec<u8>>,
    raw: Vec<u8>,
    /// Sorted list of all key/value pairs; values are RLP encoded.
    pairs: Vec<(String, Vec<u8>)>,
}

impl Record {
    pub fn new() -> Record {
        Record::default()
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Go `SetSeq`: invalidates the signature.
    pub fn set_seq(&mut self, s: u64) {
        self.signature = None;
        self.raw.clear();
        self.seq = s;
    }

    /// Go `Load`.
    pub fn load<E: Entry + ?Sized>(&self, e: &mut E) -> Result<(), Error> {
        let key = e.enr_key();
        match self.pairs.binary_search_by(|p| p.0.as_str().cmp(key.as_str())) {
            Ok(i) => e
                .decode_value(&self.pairs[i].1)
                .map_err(|err| Error::Key(KeyError { key, err: Box::new(Error::Other(err)) })),
            Err(_) => Err(Error::Key(KeyError { key, err: Box::new(Error::NotFound) })),
        }
    }

    /// Go `Set`: panics if the entry cannot be encoded (like Go).
    pub fn set<E: Entry + ?Sized>(&mut self, e: &E) {
        let key = e.enr_key();
        let blob = e.encode_value().unwrap_or_else(|err| panic!("enr: can't encode {key}: {err}"));
        self.invalidate();
        match self.pairs.binary_search_by(|p| p.0.as_str().cmp(key.as_str())) {
            Ok(i) => self.pairs[i].1 = blob,
            Err(i) => self.pairs.insert(i, (key, blob)),
        }
    }

    fn invalidate(&mut self) {
        if self.signature.is_some() {
            self.seq += 1;
        }
        self.signature = None;
        self.raw.clear();
    }

    /// Go `Signature`.
    pub fn signature(&self) -> Option<&[u8]> {
        self.signature.as_deref()
    }

    /// Go `EncodeRLP`: the cached signed encoding.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        if self.signature.is_none() {
            return Err(Error::EncodeUnsigned);
        }
        Ok(self.raw.clone())
    }

    /// The cached raw encoding (empty when unsigned).
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// Go `rlp.DecodeBytes(b, &r)`.
    pub fn decode(b: &[u8]) -> Result<Record, Error> {
        let mut rest = b;
        let r = decode_record(&mut rest)?;
        if !rest.is_empty() {
            return Err(Error::Other("rlp: input contains more than one value".into()));
        }
        Ok(r)
    }

    /// Go `IdentityScheme`.
    pub fn identity_scheme(&self) -> String {
        let mut id = ID(String::new());
        let _ = self.load(&mut id);
        id.0
    }

    /// Go `VerifySignature`.
    pub fn verify_signature(&self, s: &dyn IdentityScheme) -> Result<(), Error> {
        s.verify(self, self.signature.as_deref().unwrap_or(&[]))
    }

    /// Go `SetSig`: `Some((scheme, sig))` verifies and stores, `None` clears.
    pub fn set_sig(&mut self, s: Option<(&dyn IdentityScheme, &[u8])>) -> Result<(), Error> {
        match s {
            Some((scheme, sig)) => {
                scheme.verify(self, sig)?;
                let raw = self.encode_with(sig)?;
                self.signature = Some(sig.to_vec());
                self.raw = raw;
            }
            None => {
                self.signature = None;
                self.raw.clear();
            }
        }
        Ok(())
    }

    /// Go `AppendElements`: appends seq and the key/value pairs as RLP items.
    pub fn append_elements(&self, out: &mut Vec<u8>) {
        quorum_rlp::append_uint64(out, self.seq);
        for (k, v) in &self.pairs {
            quorum_rlp::append_bytes(out, k.as_bytes());
            out.extend_from_slice(v);
        }
    }

    fn encode_with(&self, sig: &[u8]) -> Result<Vec<u8>, Error> {
        let mut raw = Vec::new();
        quorum_rlp::encode_list(&mut raw, |o| {
            quorum_rlp::append_bytes(o, sig);
            self.append_elements(o);
        });
        if raw.len() > SIZE_LIMIT {
            return Err(Error::TooBig);
        }
        Ok(raw)
    }

    /// The key/value pairs, sorted by key.
    pub fn pairs(&self) -> &[(String, Vec<u8>)] {
        &self.pairs
    }
}

/// Go `Record.DecodeRLP`/`decodeRecord`.
impl Decodable for Record {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let rec = decode_record(buf).map_err(|e| match e {
            Error::Other(s) => quorum_rlp::Error::Custom(s),
            other => quorum_rlp::Error::Custom(other.to_string()),
        })?;
        Ok(rec)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "enr.Record".into()
    }
}

/// Go `EncodeRLP`: writes the signed raw record (nothing is written for unsigned records;
/// use [`Record::encode`] to get Go's `errEncodeUnsigned`).
impl Encodable for Record {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw);
    }
}

fn is_eol(e: &quorum_rlp::Error) -> bool {
    matches!(e, quorum_rlp::Error::TooFewElements)
}

fn decode_record(buf: &mut &[u8]) -> Result<Record, Error> {
    let mut outer = Stream::from_bytes(*buf, 0);
    let raw = outer.raw().map_err(Error::from)?.to_vec();
    *buf = &buf[raw.len()..];
    if raw.len() > SIZE_LIMIT {
        return Err(Error::TooBig);
    }
    let mut s = Stream::from_bytes(&raw, 0);
    s.list().map_err(Error::from)?;
    let mut dec = Record::default();
    match s.decode::<Vec<u8>>() {
        Ok(sig) => dec.signature = Some(sig),
        Err(e) if is_eol(&e) => return Err(Error::IncompleteList),
        Err(e) => return Err(e.into()),
    }
    match s.decode::<u64>() {
        Ok(seq) => dec.seq = seq,
        Err(e) if is_eol(&e) => return Err(Error::IncompleteList),
        Err(e) => return Err(e.into()),
    }
    let mut prevkey = String::new();
    let mut i = 0;
    loop {
        let k = match s.decode::<String>() {
            Ok(k) => k,
            Err(e) if is_eol(&e) => break,
            Err(e) => return Err(e.into()),
        };
        let v = match s.decode::<RawValue>() {
            Ok(v) => v.0,
            Err(e) if is_eol(&e) => return Err(Error::IncompletePair),
            Err(e) => return Err(e.into()),
        };
        if i > 0 {
            if k == prevkey {
                return Err(Error::DuplicateKey);
            }
            if k < prevkey {
                return Err(Error::NotSorted);
            }
        }
        prevkey.clone_from(&k);
        dec.pairs.push((k, v));
        i += 1;
    }
    s.list_end().map_err(Error::from)?;
    dec.raw = raw;
    Ok(dec)
}

/// Decodes one RLP string value (helper for entries).
pub(crate) fn decode_string_bytes(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut b = raw;
    let v = decode_bytes(&mut b).map_err(|e| e.to_string())?.to_vec();
    if !b.is_empty() {
        return Err("rlp: input contains more than one value".into());
    }
    Ok(v)
}

/// Decodes an RLP string into a Go byte-slice type named `gotype`.
pub(crate) fn decode_typed_bytes_pub(raw: &[u8], gotype: &str) -> Result<Vec<u8>, String> {
    entries::decode_typed_bytes(raw, gotype)
}
