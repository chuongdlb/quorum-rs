use crate::batch::Batcher;
use crate::error::Result;
use crate::iterator::Iteratee;

/// Go `ethdb.KeyValueReader`.
pub trait KeyValueReader {
    /// Retrieves if a key is present in the key-value data store.
    fn has(&self, key: &[u8]) -> Result<bool>;
    /// Retrieves the given key if it's present; otherwise an error for which
    /// [`Error::is_not_found`](crate::Error::is_not_found) is true.
    fn get(&self, key: &[u8]) -> Result<Vec<u8>>;
}

/// Go `ethdb.KeyValueWriter`.
pub trait KeyValueWriter {
    /// Inserts the given value into the key-value data store.
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()>;
    /// Removes the key from the key-value data store.
    fn delete(&self, key: &[u8]) -> Result<()>;
}

/// Go `ethdb.Stater`.
pub trait Stater {
    /// Returns a particular internal stat of the database.
    fn stat(&self, property: &str) -> Result<String>;
}

/// Go `ethdb.Compacter`.
pub trait Compacter {
    /// Flattens the underlying data store for the given key range. An empty `start` is
    /// treated as a key before all keys in the store, an empty `limit` as a key after all
    /// keys (Go `nil`); both empty compacts the entire store.
    fn compact(&self, start: &[u8], limit: &[u8]) -> Result<()>;
}

/// Go `io.Closer`.
pub trait Closer {
    fn close(&self) -> Result<()>;
}

/// Go `ethdb.KeyValueStore`.
pub trait KeyValueStore:
    KeyValueReader + KeyValueWriter + Batcher + Iteratee + Stater + Compacter + Closer + Send + Sync
{
}

impl<T> KeyValueStore for T where
    T: KeyValueReader
        + KeyValueWriter
        + Batcher
        + Iteratee
        + Stater
        + Compacter
        + Closer
        + Send
        + Sync
{
}

/// Go `ethdb.AncientReader`.
pub trait AncientReader {
    /// Whether the specified data exists in the ancient store.
    fn has_ancient(&self, kind: &str, number: u64) -> Result<bool>;
    /// Retrieves an ancient binary blob from the append-only immutable files.
    fn ancient(&self, kind: &str, number: u64) -> Result<Vec<u8>>;
    /// The number of items in the ancient store.
    fn ancients(&self) -> Result<u64>;
    /// The ancient size of the specified category.
    fn ancient_size(&self, kind: &str) -> Result<u64>;
}

/// Go `ethdb.AncientWriter`.
pub trait AncientWriter {
    /// Injects all binary blobs belonging to a block at the end of the append-only
    /// immutable table files.
    fn append_ancient(
        &self,
        number: u64,
        hash: &[u8],
        header: &[u8],
        body: &[u8],
        receipt: &[u8],
        td: &[u8],
    ) -> Result<()>;
    /// Discards all but the first `n` ancient data from the ancient store.
    fn truncate_ancients(&self, n: u64) -> Result<()>;
    /// Flushes all in-memory ancient store data to disk.
    fn sync(&self) -> Result<()>;
}

/// Go `ethdb.Reader`.
pub trait Reader: KeyValueReader + AncientReader {}
impl<T: KeyValueReader + AncientReader> Reader for T {}

/// Go `ethdb.Writer`.
pub trait Writer: KeyValueWriter + AncientWriter {}
impl<T: KeyValueWriter + AncientWriter> Writer for T {}

/// Go `ethdb.AncientStore`.
pub trait AncientStore: AncientReader + AncientWriter + Closer + Send + Sync {}
impl<T: AncientReader + AncientWriter + Closer + Send + Sync> AncientStore for T {}

/// Go `ethdb.Database`.
pub trait Database:
    Reader + Writer + Batcher + Iteratee + Stater + Compacter + Closer + Send + Sync
{
}
impl<T> Database for T where
    T: Reader + Writer + Batcher + Iteratee + Stater + Compacter + Closer + Send + Sync
{
}
