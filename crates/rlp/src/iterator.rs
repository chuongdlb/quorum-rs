//! Port of `rlp/iterator.go`.

use crate::raw::read_kind;
use crate::{Error, Kind, Result};

/// Go `listIterator`: iterates over the raw elements of an encoded list.
///
/// As in Go, a malformed element sets [`ListIterator::err`] and does not advance, so
/// callers must check `err()` after each successful `next()`.
#[derive(Clone, Debug)]
pub struct ListIterator<'a> {
    data: &'a [u8],
    next: &'a [u8],
    err: Option<Error>,
}

impl<'a> ListIterator<'a> {
    /// Go `NewListIterator`: creates an iterator for the list encoded in `data`.
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let (k, t, c) = read_kind(data)?;
        if k != Kind::List {
            return Err(Error::ExpectedList);
        }
        Ok(ListIterator { data: &data[t..t + c], next: &[], err: None })
    }

    /// Go `Next`: moves to the next element; returns false at the end of the list.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> bool {
        if self.data.is_empty() {
            return false;
        }
        match read_kind(self.data) {
            Ok((_, t, c)) => {
                self.next = &self.data[..t + c];
                self.data = &self.data[t + c..];
                self.err = None;
            }
            Err(e) => {
                self.next = &self.data[..0];
                self.err = Some(e);
            }
        }
        true
    }

    /// Go `Value`: the raw encoding of the current element.
    pub fn value(&self) -> &'a [u8] {
        self.next
    }

    /// Go `Err`: the error of the last `next()`, if any.
    pub fn err(&self) -> Option<&Error> {
        self.err.as_ref()
    }
}
