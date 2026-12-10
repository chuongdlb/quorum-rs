//! Port of `core/tx_noncer.go`.

use quorum_common::Address;
use quorum_state::StateDb;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;

/// Holder of a thread-confined state object inside the pool's mutexes.
///
/// A `StateDb` is built of `Rc`/`RefCell` values and is therefore neither `Send` nor `Sync`.
/// The transaction pool keeps its states behind `Mutex`es and never lets a reference or clone
/// of the `Rc` out of the guarded section: the value is created fresh (`new` copies the state,
/// so no `Rc` shared with any other thread exists), only ever touched while the owning mutex is
/// held, and only dropped together with its owner. Under these conditions moving the value
/// between threads is sound.
pub(crate) struct StateCell(Rc<StateDb>);

// SAFETY: see the type documentation: the `Rc` graph inside is exclusively owned by this
// wrapper, which is only reachable through a `Mutex`.
unsafe impl Send for StateCell {}

impl StateCell {
    /// Takes a private copy of `state` so that no `Rc` is shared with the caller's thread.
    pub(crate) fn new(state: &StateDb) -> StateCell {
        StateCell(Rc::new(state.copy()))
    }

    pub(crate) fn get(&self) -> &StateDb {
        &self.0
    }
}

struct Inner {
    fallback: StateCell,
    nonces: HashMap<Address, u64>,
}

/// txNoncer is a tiny virtual state database to manage the executable nonces of accounts in the
/// pool, falling back to reading from a real state database if an account is unknown.
pub(crate) struct TxNoncer {
    /// We use mutex for get operation is the underlying state will mutate db even for read
    /// access.
    inner: Mutex<Inner>,
}

impl TxNoncer {
    /// newTxNoncer creates a new virtual state database to track the pool nonces.
    pub(crate) fn new(statedb: &StateDb) -> TxNoncer {
        TxNoncer { inner: Mutex::new(Inner { fallback: StateCell::new(statedb), nonces: HashMap::new() }) }
    }

    /// Tests: runs `f` on the fallback state (Go's tests share one `*state.StateDB` between the
    /// chain, the pool and the noncer).
    #[cfg(test)]
    pub(crate) fn with_fallback<R>(&self, f: impl FnOnce(&StateDb) -> R) -> R {
        f(self.inner.lock().unwrap().fallback.get())
    }

    /// get returns the current nonce of an account, falling back to a real state database if the
    /// account is unknown.
    pub(crate) fn get(&self, addr: &Address) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let Inner { fallback, nonces } = &mut *g;
        *nonces.entry(*addr).or_insert_with(|| fallback.get().get_nonce(addr))
    }

    /// set inserts a new virtual nonce into the virtual state database to be returned whenever
    /// the pool requests it instead of reaching into the real state database.
    pub(crate) fn set(&self, addr: &Address, nonce: u64) {
        self.inner.lock().unwrap().nonces.insert(*addr, nonce);
    }

    /// setIfLower updates a new virtual nonce into the virtual state database if the the new
    /// one is lower.
    pub(crate) fn set_if_lower(&self, addr: &Address, nonce: u64) {
        let mut g = self.inner.lock().unwrap();
        let Inner { fallback, nonces } = &mut *g;
        let cur = nonces.entry(*addr).or_insert_with(|| fallback.get().get_nonce(addr));
        if *cur <= nonce {
            return;
        }
        *cur = nonce;
    }
}
