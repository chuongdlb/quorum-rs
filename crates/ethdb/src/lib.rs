//! Port of go-ethereum/GoQuorum `ethdb` (key-value layer), `ethdb/memorydb`,
//! `ethdb/leveldb` and `core/rawdb` storage plumbing.

mod batch;
mod database;
mod error;
mod iterator;

pub mod dbtest;
pub mod leveldb;
pub mod memorydb;
pub mod rawdb;

pub use batch::{Batch, Batcher, HookedBatch, IDEAL_BATCH_SIZE};
pub use database::{
    AncientReader, AncientStore, AncientWriter, Closer, Compacter, Database, KeyValueReader,
    KeyValueStore, KeyValueWriter, Reader, Stater, Writer,
};
pub use error::{Error, Result};
pub use iterator::{DbIterator, Iteratee};
