//! Port of `internal/ethapi/addrlock.go`.

use quorum_common::Address;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

/// A per-address mutex whose lock and unlock may happen in different call frames (Go's
/// `sync.Mutex` is not tied to a guard).
#[derive(Default)]
struct AddrMutex {
    locked: Mutex<bool>,
    cv: Condvar,
}

impl AddrMutex {
    fn lock(&self) {
        let mut g = self.locked.lock().unwrap();
        while *g {
            g = self.cv.wait(g).unwrap();
        }
        *g = true;
    }
    fn unlock(&self) {
        *self.locked.lock().unwrap() = false;
        self.cv.notify_one();
    }
}

#[derive(Default)]
pub struct AddrLocker {
    locks: Mutex<HashMap<Address, Arc<AddrMutex>>>,
}

impl AddrLocker {
    pub fn new() -> AddrLocker {
        AddrLocker::default()
    }

    /// `lock` returns the lock of the given address.
    fn lock(&self, address: &Address) -> Arc<AddrMutex> {
        self.locks.lock().unwrap().entry(*address).or_default().clone()
    }

    /// `LockAddr` locks an account's mutex. This is used to prevent another tx getting the
    /// same nonce until the lock is released. The mutex prevents the (an identical) nonce from
    /// being read again during the time that the first transaction is being signed.
    pub fn lock_addr(&self, address: &Address) {
        self.lock(address).lock();
    }

    /// `UnlockAddr` unlocks the mutex of the given account.
    pub fn unlock_addr(&self, address: &Address) {
        self.lock(address).unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_excludes_second_locker_until_unlock() {
        let l = Arc::new(AddrLocker::new());
        let a = Address([1; 20]);
        l.lock_addr(&a);
        let l2 = l.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let h = std::thread::spawn(move || {
            l2.lock_addr(&a);
            tx.send(()).unwrap();
            l2.unlock_addr(&a);
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "second locker must block");
        l.unlock_addr(&a);
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("second locker proceeds after unlock");
        h.join().unwrap();
        // a different address is independent
        l.lock_addr(&Address([2; 20]));
        l.unlock_addr(&Address([2; 20]));
    }
}
