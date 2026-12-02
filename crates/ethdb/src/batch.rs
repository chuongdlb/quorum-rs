use crate::database::KeyValueWriter;
use crate::error::Result;

/// Go `ethdb.IdealBatchSize`: the amount of data after which a batch should be written out.
pub const IDEAL_BATCH_SIZE: usize = 100 * 1024;

/// Go `ethdb.Batch`: a write-only database that buffers changes until `write`.
/// A batch must not be used concurrently, the interior mutability only exists so that a
/// batch can stand in for any [`KeyValueWriter`].
pub trait Batch: KeyValueWriter + Send + Sync {
    /// Amount of data queued up for writing.
    fn value_size(&self) -> usize;
    /// Flushes any accumulated data to disk.
    fn write(&self) -> Result<()>;
    /// Resets the batch for reuse.
    fn reset(&self);
    /// Replays the batch contents.
    fn replay(&self, w: &dyn KeyValueWriter) -> Result<()>;
}

/// Go `ethdb.Batcher`.
pub trait Batcher {
    /// Creates a write-only database that buffers changes to its host db until a final
    /// write is called.
    fn new_batch(&self) -> Box<dyn Batch>;
}

/// Go `ethdb.HookedBatch`: a batch with callbacks on every insertion and removal.
pub struct HookedBatch {
    pub batch: Box<dyn Batch>,
    pub on_put: Option<Box<dyn Fn(&[u8], &[u8]) + Send + Sync>>,
    pub on_delete: Option<Box<dyn Fn(&[u8]) + Send + Sync>>,
}

impl KeyValueWriter for HookedBatch {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        if let Some(f) = &self.on_put {
            f(key, value);
        }
        self.batch.put(key, value)
    }

    fn delete(&self, key: &[u8]) -> Result<()> {
        if let Some(f) = &self.on_delete {
            f(key);
        }
        self.batch.delete(key)
    }
}

impl Batch for HookedBatch {
    fn value_size(&self) -> usize {
        self.batch.value_size()
    }
    fn write(&self) -> Result<()> {
        self.batch.write()
    }
    fn reset(&self) {
        self.batch.reset()
    }
    fn replay(&self, w: &dyn KeyValueWriter) -> Result<()> {
        self.batch.replay(w)
    }
}
