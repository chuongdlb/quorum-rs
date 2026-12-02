//! Port of Go `rlp.Stream` (rlp/decode.go): piecewise decoding from a reader with an
//! optional input limit.

use crate::raw::head_size;
use crate::{append_header, top_level_ctx, Decodable, Error, Kind, Result};
use std::io::Read;

#[derive(Clone, Copy, Debug)]
struct ListPos {
    pos: u64,
    size: u64,
}

/// Go `rlp.Stream`.
///
/// When decoding a list and the input position reaches the declared length of the list,
/// all operations return [`EOL`](crate::EOL); the end of the list must be acknowledged
/// with [`Stream::list_end`].
///
/// Unlike Go, a non-`io.ByteReader` input is not wrapped in a buffer: pass a buffered
/// reader (e.g. `std::io::BufReader`) or a byte slice. Go's automatic input limit for
/// `*bytes.Reader` is available as [`Stream::from_bytes`].
pub struct Stream<R> {
    r: R,
    /// Number of bytes remaining to be read from r.
    remaining: u64,
    limited: bool,
    /// Kind of value ahead; `None` is Go's `kind == -1` (re-armed).
    kind: Option<Kind>,
    /// Size of value ahead.
    size: u64,
    /// Value of single byte in type tag.
    byteval: u8,
    /// Error from last readKind.
    kinderr: Option<Error>,
    stack: Vec<ListPos>,
    /// Header bytes consumed by the last readKind (used by `decode` to reproduce
    /// header errors with the target's type context).
    header: [u8; 9],
    header_len: usize,
}

impl<R: Read> Stream<R> {
    /// Go `NewStream(r, inputLimit)`: a non-zero `input_limit` bounds the total input.
    pub fn new(r: R, input_limit: u64) -> Self {
        let mut s = Stream {
            r,
            remaining: 0,
            limited: false,
            kind: None,
            size: 0,
            byteval: 0,
            kinderr: None,
            stack: Vec::new(),
            header: [0; 9],
            header_len: 0,
        };
        s.set_limit(input_limit);
        s
    }

    /// Go `NewListStream(r, len)`: a stream that pretends to be positioned at an encoded
    /// list of the given length.
    pub fn new_list_stream(r: R, len: u64) -> Self {
        let mut s = Self::new(r, len);
        s.kind = Some(Kind::List);
        s.size = len;
        s
    }

    fn set_limit(&mut self, input_limit: u64) {
        if input_limit > 0 {
            self.remaining = input_limit;
            self.limited = true;
        } else {
            self.remaining = 0;
            self.limited = false;
        }
    }

    fn reset_state(&mut self) {
        self.stack.clear();
        self.size = 0;
        self.kind = None;
        self.kinderr = None;
        self.byteval = 0;
        self.header_len = 0;
    }

    /// Go `Stream.Reset(r, inputLimit)`.
    pub fn reset(&mut self, r: R, input_limit: u64) {
        self.r = r;
        self.set_limit(input_limit);
        self.reset_state();
    }

    /// Returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.r
    }

    /// Go `Stream.Bytes`: reads an RLP string and returns its contents.
    pub fn bytes(&mut self) -> Result<Vec<u8>> {
        let (kind, size) = self.kind()?;
        match kind {
            Kind::Byte => {
                self.kind = None; // rearm Kind
                Ok(vec![self.byteval])
            }
            Kind::String => {
                let b = self.read_vec(size)?;
                if size == 1 && b[0] < 128 {
                    return Err(Error::CanonSize);
                }
                Ok(b)
            }
            Kind::List => Err(Error::ExpectedString),
        }
    }

    /// Go `Stream.Raw`: reads a raw encoded value including RLP type information.
    pub fn raw(&mut self) -> Result<Vec<u8>> {
        let (kind, size) = self.kind()?;
        if kind == Kind::Byte {
            self.kind = None; // rearm Kind
            return Ok(vec![self.byteval]);
        }
        // The original header has already been read and is no longer available.
        // Read content and put a new header in front of it.
        let mut buf = Vec::with_capacity(head_size(size));
        append_header(&mut buf, size as usize, kind == Kind::List);
        let content = self.read_vec(size)?;
        buf.extend_from_slice(&content);
        Ok(buf)
    }

    /// Go `Stream.Uint`: reads an RLP string of up to 8 bytes as an unsigned integer.
    pub fn uint(&mut self) -> Result<u64> {
        self.uint_bits(64)
    }

    /// Go `Stream.uint(maxbits)`.
    pub fn uint_bits(&mut self, maxbits: u32) -> Result<u64> {
        let (kind, size) = self.kind()?;
        match kind {
            Kind::Byte => {
                if self.byteval == 0 {
                    return Err(Error::CanonInt);
                }
                self.kind = None; // rearm Kind
                Ok(self.byteval as u64)
            }
            Kind::String => {
                if size > (maxbits / 8) as u64 {
                    return Err(Error::UintOverflow(maxbits));
                }
                match self.read_uint(size as u8) {
                    // Adjust error because we're not reading a size right now.
                    Err(Error::CanonSize) => Err(Error::CanonInt),
                    Err(e) => Err(e),
                    Ok(v) if size > 0 && v < 128 => Err(Error::CanonSize),
                    Ok(v) => Ok(v),
                }
            }
            Kind::List => Err(Error::ExpectedString),
        }
    }

    /// Go `Stream.Bool`.
    pub fn bool(&mut self) -> Result<bool> {
        match self.uint_bits(8)? {
            0 => Ok(false),
            1 => Ok(true),
            n => Err(Error::InvalidBool(n)),
        }
    }

    /// Go `Stream.List`: starts decoding an RLP list and returns its content size.
    pub fn list(&mut self) -> Result<u64> {
        let (kind, size) = self.kind()?;
        if kind != Kind::List {
            return Err(Error::ExpectedList);
        }
        self.stack.push(ListPos { pos: 0, size });
        self.kind = None;
        self.size = 0;
        Ok(size)
    }

    /// Go `Stream.ListEnd`: returns to the enclosing list. The input must be positioned
    /// at the end of a list.
    pub fn list_end(&mut self) -> Result<()> {
        let Some(&tos) = self.stack.last() else {
            return Err(Error::NotInList);
        };
        if tos.pos != tos.size {
            return Err(Error::ListTooManyElements);
        }
        self.stack.pop();
        if let Some(top) = self.stack.last_mut() {
            top.pos += tos.size;
        }
        self.kind = None;
        self.size = 0;
        Ok(())
    }

    /// Go `Stream.Decode`: decodes the next value into `T`.
    ///
    /// The value is read completely and then decoded with `T`'s [`Decodable`] impl, so the
    /// result equals Go's for limited streams. For an *unlimited* reader that ends inside
    /// the value Go may report an element error found before the truncation, whereas this
    /// reports `unexpected EOF`.
    pub fn decode<T: Decodable>(&mut self) -> Result<T> {
        self.decode_inner::<T>().map_err(top_level_ctx::<T>)
    }

    fn decode_inner<T: Decodable>(&mut self) -> Result<T> {
        match self.kind() {
            Err(Error::CanonSize) if self.header_len > 0 => {
                // A malformed header: let T's decoder report it so the error carries the
                // same type context Go's typed decoder adds (or none, as for byte arrays).
                let hdr = self.header;
                let mut b = &hdr[..self.header_len];
                match T::rlp_decode(&mut b) {
                    Err(e) => Err(e),
                    Ok(_) => Err(Error::CanonSize),
                }
            }
            Err(e) => Err(e),
            Ok(_) => {
                let raw = self.raw()?;
                let mut b = &raw[..];
                T::rlp_decode(&mut b)
            }
        }
    }

    /// Go `Stream.Kind`: kind and size of the next value. For `Kind::Byte` the size is 0.
    ///
    /// The first call reads the header; later calls (until the value is consumed) return
    /// cached information, including a sticky error.
    pub fn kind(&mut self) -> Result<(Kind, u64)> {
        if self.kind.is_none() {
            self.kinderr = None;
            // Don't read further if we're at the end of the innermost list.
            if let Some(tos) = self.stack.last() {
                if tos.pos == tos.size {
                    return Err(Error::TooFewElements);
                }
            }
            match self.read_kind() {
                Ok((kind, size)) => {
                    self.kind = Some(kind);
                    self.size = size;
                    match self.stack.last() {
                        // At toplevel, check that the value is smaller than the remaining
                        // input length.
                        None => {
                            if self.limited && size > self.remaining {
                                self.kinderr = Some(Error::ValueTooLarge);
                            }
                        }
                        // Inside a list, check that the value doesn't overflow the list.
                        Some(tos) => {
                            if size > tos.size - tos.pos {
                                self.kinderr = Some(Error::ElemTooLarge);
                            }
                        }
                    }
                }
                Err((kind, e)) => {
                    self.kind = Some(kind);
                    self.size = 0;
                    self.kinderr = Some(e);
                }
            }
        }
        match &self.kinderr {
            Some(e) => Err(e.clone()),
            None => Ok((self.kind.unwrap_or(Kind::Byte), self.size)),
        }
    }

    /// Go `Stream.readKind`; on error also returns the kind Go leaves in `s.kind`.
    fn read_kind(&mut self) -> std::result::Result<(Kind, u64), (Kind, Error)> {
        self.header_len = 0;
        let b = match self.read_byte() {
            Ok(b) => b,
            Err(e) => {
                let e = if self.stack.is_empty() {
                    // At toplevel, adjust the error to actual EOF. io.EOF is used by
                    // callers to determine when to stop decoding.
                    match e {
                        Error::UnexpectedEof | Error::ValueTooLarge => Error::Eof,
                        e => e,
                    }
                } else {
                    e
                };
                return Err((Kind::Byte, e));
            }
        };
        self.header[0] = b;
        self.header_len = 1;
        self.byteval = 0;
        match b {
            0x00..=0x7f => {
                self.byteval = b;
                Ok((Kind::Byte, 0))
            }
            0x80..=0xb7 => Ok((Kind::String, (b - 0x80) as u64)),
            0xb8..=0xbf => self.read_long_size(b - 0xb7).map(|s| (Kind::String, s)).map_err(|e| (Kind::String, e)),
            0xc0..=0xf7 => Ok((Kind::List, (b - 0xc0) as u64)),
            0xf8..=0xff => self.read_long_size(b - 0xf7).map(|s| (Kind::List, s)).map_err(|e| (Kind::List, e)),
        }
    }

    /// `readUint(n)` for a header size field, recording the bytes, then the `< 56` check.
    fn read_long_size(&mut self, n: u8) -> Result<u64> {
        let n = n as usize;
        let mut sb = [0u8; 8];
        self.read_full(&mut sb[8 - n..])?;
        self.header[1..1 + n].copy_from_slice(&sb[8 - n..]);
        self.header_len = 1 + n;
        if n > 1 && sb[8 - n] == 0 {
            return Err(Error::CanonSize);
        }
        let size = u64::from_be_bytes(sb);
        if size < 56 {
            return Err(Error::CanonSize);
        }
        Ok(size)
    }

    /// Go `Stream.readUint`.
    fn read_uint(&mut self, size: u8) -> Result<u64> {
        match size {
            0 => {
                self.kind = None; // rearm Kind
                Ok(0)
            }
            1 => self.read_byte().map(|b| b as u64),
            _ => {
                let start = 8 - size as usize;
                let mut b = [0u8; 8];
                self.read_full(&mut b[start..])?;
                if b[start] == 0 {
                    // readUint is also used to decode integer values; callers adjust the
                    // error to ErrCanonInt in that case.
                    return Err(Error::CanonSize);
                }
                Ok(u64::from_be_bytes(b))
            }
        }
    }

    /// Reads `size` content bytes into a new vector without trusting `size` for the
    /// allocation (an unlimited stream may announce more than it has).
    fn read_vec(&mut self, size: u64) -> Result<Vec<u8>> {
        self.will_read(size)?;
        const CHUNK: u64 = 1 << 16;
        if size <= CHUNK {
            let mut b = vec![0u8; size as usize];
            self.r.read_exact(&mut b).map_err(Error::from_io)?;
            return Ok(b);
        }
        let mut b = Vec::with_capacity(CHUNK as usize);
        let n = (&mut self.r).take(size).read_to_end(&mut b).map_err(Error::from_io)?;
        if (n as u64) < size {
            return Err(Error::UnexpectedEof);
        }
        Ok(b)
    }

    /// Go `Stream.readFull`.
    fn read_full(&mut self, buf: &mut [u8]) -> Result<()> {
        self.will_read(buf.len() as u64)?;
        self.r.read_exact(buf).map_err(Error::from_io)
    }

    /// Go `Stream.readByte`.
    fn read_byte(&mut self) -> Result<u8> {
        self.will_read(1)?;
        let mut b = [0u8; 1];
        self.r.read_exact(&mut b).map_err(Error::from_io)?;
        Ok(b[0])
    }

    /// Go `Stream.willRead`.
    fn will_read(&mut self, n: u64) -> Result<()> {
        self.kind = None; // rearm Kind
        if let Some(tos) = self.stack.last_mut() {
            // check list overflow
            if n > tos.size - tos.pos {
                return Err(Error::ElemTooLarge);
            }
            tos.pos += n;
        }
        if self.limited {
            if n > self.remaining {
                return Err(Error::ValueTooLarge);
            }
            self.remaining -= n;
        }
        Ok(())
    }
}

impl<'a> Stream<&'a [u8]> {
    /// Go `NewStream(bytes.NewReader(b), inputLimit)`: with `input_limit == 0` the limit is
    /// the length of `b` (Go's automatic limit for `*bytes.Reader`).
    pub fn from_bytes(b: &'a [u8], input_limit: u64) -> Self {
        let mut s = Self::new(b, input_limit);
        if input_limit == 0 {
            s.remaining = b.len() as u64;
            s.limited = true;
        }
        s
    }

    /// Go `Stream.Reset(bytes.NewReader(b), inputLimit)`.
    pub fn reset_bytes(&mut self, b: &'a [u8], input_limit: u64) {
        self.reset(b, input_limit);
        if input_limit == 0 {
            self.remaining = b.len() as u64;
            self.limited = true;
        }
    }
}
