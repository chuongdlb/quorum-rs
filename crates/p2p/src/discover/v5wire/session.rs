//! Port of `p2p/discover/v5wire/session.go`.

use super::crypto::{Nonce, GCM_NONCE_SIZE};
use super::msg::Whoareyou;
use crate::enode::ID;
use quorum_common::duration::Duration;
use quorum_common::mclock::{AbsTime, Clock};
use quorum_crypto::{generate_key, PrivateKey};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

pub const HANDSHAKE_TIMEOUT: Duration = Duration(1_000_000_000);

/// Go `session`: contains session information.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Session {
    pub write_key: Vec<u8>,
    pub read_key: Vec<u8>,
    pub nonce_counter: u32,
}

impl Session {
    /// Go `keysFlipped`: returns a copy of s with the read and write keys flipped.
    pub fn keys_flipped(&self) -> Session {
        Session { write_key: self.read_key.clone(), read_key: self.write_key.clone(), nonce_counter: self.nonce_counter }
    }
}

/// Go `sessionID`: identifies a session or handshake.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct SessionId {
    pub id: ID,
    pub addr: String,
}

type NonceGen = Box<dyn Fn(u32) -> Result<Nonce, String> + Send>;
type MaskingIvGen = Box<dyn Fn(&mut [u8]) -> Result<(), String> + Send>;
type EphemeralKeyGen = Box<dyn Fn() -> Result<PrivateKey, String> + Send>;

/// Go `SessionCache`: keeps negotiated encryption keys and state for in-progress handshakes
/// in the Discovery v5 wire protocol. Sessions are kept in an LRU cache.
pub struct SessionCache {
    max_items: usize,
    tick: u64,
    sessions: HashMap<SessionId, (Session, u64)>,
    lru: BTreeMap<u64, SessionId>,
    handshakes: HashMap<SessionId, Whoareyou>,
    clock: Arc<dyn Clock>,

    // hooks for overriding randomness.
    pub nonce_gen: NonceGen,
    pub masking_iv_gen: MaskingIvGen,
    pub ephemeral_key_gen: EphemeralKeyGen,
}

impl SessionCache {
    /// Go `NewSessionCache`.
    pub fn new(max_items: usize, clock: Arc<dyn Clock>) -> SessionCache {
        SessionCache {
            max_items,
            tick: 0,
            sessions: HashMap::new(),
            lru: BTreeMap::new(),
            handshakes: HashMap::new(),
            clock,
            nonce_gen: Box::new(generate_nonce),
            masking_iv_gen: Box::new(generate_masking_iv),
            ephemeral_key_gen: Box::new(|| Ok(generate_key())),
        }
    }

    /// Go `nextNonce`: creates a nonce for encrypting a message to the given session.
    pub fn next_nonce(&self, s: &mut Session) -> Result<Nonce, String> {
        s.nonce_counter = s.nonce_counter.wrapping_add(1);
        (self.nonce_gen)(s.nonce_counter)
    }

    fn touch(&mut self, key: &SessionId) -> Option<&mut Session> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.sessions.get_mut(key)?;
        self.lru.remove(&entry.1);
        entry.1 = tick;
        self.lru.insert(tick, key.clone());
        Some(&mut entry.0)
    }

    /// Go `session`: returns the current session for the given node, if any (a copy).
    pub fn session(&mut self, id: &ID, addr: &str) -> Option<Session> {
        self.touch(&SessionId { id: *id, addr: addr.to_string() }).map(|s| s.clone())
    }

    /// Mutable access to the cached session (Go returns a pointer to the shared object).
    pub fn session_mut(&mut self, id: &ID, addr: &str) -> Option<&mut Session> {
        self.touch(&SessionId { id: *id, addr: addr.to_string() })
    }

    /// Go `readKey`: returns the current read key for the given node.
    pub fn read_key(&mut self, id: &ID, addr: &str) -> Option<Vec<u8>> {
        self.session(id, addr).map(|s| s.read_key)
    }

    /// Go `storeNewSession`: stores new encryption keys in the cache.
    pub fn store_new_session(&mut self, id: &ID, addr: &str, s: Session) {
        let key = SessionId { id: *id, addr: addr.to_string() };
        self.tick += 1;
        if let Some((_, old)) = self.sessions.remove(&key) {
            self.lru.remove(&old);
        }
        self.sessions.insert(key.clone(), (s, self.tick));
        self.lru.insert(self.tick, key);
        while self.sessions.len() > self.max_items {
            let (&oldest, _) = self.lru.iter().next().unwrap();
            let k = self.lru.remove(&oldest).unwrap();
            self.sessions.remove(&k);
        }
    }

    /// Go `getHandshake`: gets the handshake challenge we previously sent to the given remote
    /// node.
    pub fn get_handshake(&self, id: &ID, addr: &str) -> Option<&Whoareyou> {
        self.handshakes.get(&SessionId { id: *id, addr: addr.to_string() })
    }

    /// Go `storeSentHandshake`: stores the handshake challenge sent to the given remote node.
    pub fn store_sent_handshake(&mut self, id: &ID, addr: &str, challenge: &mut Whoareyou) {
        challenge.sent = self.clock.now();
        self.handshakes.insert(SessionId { id: *id, addr: addr.to_string() }, challenge.clone());
    }

    /// Go `deleteHandshake`: deletes handshake data for the given node.
    pub fn delete_handshake(&mut self, id: &ID, addr: &str) {
        self.handshakes.remove(&SessionId { id: *id, addr: addr.to_string() });
    }

    /// Go `handshakeGC`: deletes timed-out handshakes.
    pub fn handshake_gc(&mut self) {
        let deadline = AbsTime(self.clock.now().0.wrapping_sub(HANDSHAKE_TIMEOUT.0));
        self.handshakes.retain(|_, c| !(c.sent < deadline));
    }

    pub fn handshake_count(&self) -> usize {
        self.handshakes.len()
    }
}

/// Go `generateNonce`.
pub fn generate_nonce(counter: u32) -> Result<Nonce, String> {
    let mut n = [0u8; GCM_NONCE_SIZE];
    n[..4].copy_from_slice(&counter.to_be_bytes());
    getrandom::fill(&mut n[4..]).map_err(|e| e.to_string())?;
    Ok(n)
}

/// Go `generateMaskingIV`.
pub fn generate_masking_iv(buf: &mut [u8]) -> Result<(), String> {
    getrandom::fill(buf).map_err(|e| e.to_string())
}
