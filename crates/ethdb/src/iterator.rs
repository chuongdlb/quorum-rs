use crate::error::Result;

/// Go `ethdb.Iterator`. Keys and values returned by [`key`](DbIterator::key) and
/// [`value`](DbIterator::value) are valid until the next call to `next`.
pub trait DbIterator: Send {
    /// Moves the iterator to the next key/value pair. Returns false once exhausted.
    fn next(&mut self) -> bool;
    /// Any accumulated error. Exhausting all pairs is not an error.
    fn error(&self) -> Result<()>;
    /// Key of the current pair, empty when done (Go `nil`).
    fn key(&self) -> &[u8];
    /// Value of the current pair, empty when done (Go `nil`).
    fn value(&self) -> &[u8];
    /// Releases associated resources. May be called multiple times; also done on drop.
    fn release(&mut self);
}

/// Go `ethdb.Iteratee`.
pub trait Iteratee {
    /// Creates a binary-alphabetical iterator over the keys with the given `prefix`,
    /// starting at `start` (the prefix is NOT part of `start`), or after it if it does
    /// not exist.
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator>;
}
