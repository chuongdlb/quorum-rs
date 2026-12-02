//! Port of `eth/peerset.go` and `eth/peer.go`: the collection of active peers participating in
//! the `eth` protocol, with or without the `snap` extension.

use crate::protocols::eth::{self, Peer as EthProtoPeer};
use crate::protocols::snap;
use quorum_common::{Hash, U256};
use quorum_p2p::peer_error::{DiscReason, Error as P2pError};
use quorum_p2p::util::Signal;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// The errors of the peer set (Go `errPeerSetClosed`, `errPeerAlreadyRegistered`,
/// `errPeerNotRegistered`, `errSnapWithoutEth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerSetError {
    /// A peer is attempted to be added or removed from the peer set after it has been
    /// terminated.
    Closed,
    /// A peer is attempted to be added to the peer set, but one with the same id already
    /// exists.
    AlreadyRegistered,
    /// A peer is attempted to be removed from a peer set, but no peer with the given id
    /// exists.
    NotRegistered,
    /// A peer attempts to connect only on the snap protocol without advertizing the eth main
    /// protocol.
    SnapWithoutEth,
}

impl fmt::Display for PeerSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PeerSetError::Closed => "peerset closed",
            PeerSetError::AlreadyRegistered => "peer already registered",
            PeerSetError::NotRegistered => "peer not registered",
            PeerSetError::SnapWithoutEth => "peer connected on snap without compatible eth support",
        })
    }
}

impl std::error::Error for PeerSetError {}

impl From<PeerSetError> for P2pError {
    fn from(e: PeerSetError) -> P2pError {
        P2pError::msg(e.to_string())
    }
}

/// A big integer as a JSON number (Go marshals `*big.Int` that way).
pub(crate) fn big_json(v: &U256) -> serde_json::Value {
    serde_json::from_str(&v.to_string()).unwrap_or_else(|_| serde_json::Value::String(v.to_string()))
}

/// Go `ethPeerInfo`: a short summary of the `eth` sub-protocol metadata known about a
/// connected peer.
#[derive(Clone, Debug, PartialEq)]
pub struct EthPeerInfo {
    /// Ethereum protocol version negotiated
    pub version: u32,
    /// Total difficulty of the peer's blockchain
    pub difficulty: U256,
    /// Hex hash of the peer's best owned block
    pub head: String,
}

impl EthPeerInfo {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"version": self.version, "difficulty": big_json(&self.difficulty), "head": self.head})
    }
}

/// Go `snapPeer`: a wrapper around `snap.Peer` to maintain a few extra metadata.
pub struct SnapPeer {
    pub peer: Arc<snap::Peer>,
}

impl SnapPeer {
    /// Go `info`: the `snapPeerInfo` JSON (`{"version": n}`).
    pub fn info(&self) -> serde_json::Value {
        serde_json::json!({"version": self.peer.version()})
    }
}

/// Go `time.AfterFunc` + `Stop`: a one-shot timer running a future when it fires.
pub struct SyncDrop {
    cancel: Signal,
}

impl SyncDrop {
    /// Starts the timer: `f` runs once `timeout` elapsed, unless `stop` was called first.
    pub fn start<F: Future<Output = ()> + Send + 'static>(timeout: Duration, f: F) -> SyncDrop {
        let cancel = Signal::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(timeout) => {
                    if !c.is_fired() {
                        f.await
                    }
                }
                _ = c.wait() => {}
            }
        });
        SyncDrop { cancel }
    }

    /// Go `Stop`.
    pub fn stop(&self) {
        self.cancel.fire();
    }
}

/// Go `ethPeer`: a wrapper around `eth.Peer` to maintain a few extra metadata.
pub struct EthPeer {
    pub peer: Arc<EthProtoPeer>,
    /// Satellite `snap` connection
    pub snap_ext: Option<SnapPeer>,
    /// Quorum: the `qlight` peer sharing the connection (Go `ethPeer.qlight`)
    pub qlight: Option<Arc<crate::protocols::qlight::Peer>>,
    /// Connection dropper if `eth` sync progress isn't validated in time
    sync_drop: Mutex<Option<SyncDrop>>,
}

impl EthPeer {
    pub(crate) fn new(peer: Arc<EthProtoPeer>, snap_ext: Option<Arc<snap::Peer>>) -> EthPeer {
        EthPeer { peer, snap_ext: snap_ext.map(|peer| SnapPeer { peer }), qlight: None, sync_drop: Mutex::new(None) }
    }

    pub fn id(&self) -> &str {
        self.peer.id()
    }

    /// Go `info`: gathers and returns some `eth` protocol metadata known about a peer.
    pub fn info(&self) -> EthPeerInfo {
        let (hash, td) = self.peer.head();
        EthPeerInfo { version: self.peer.version(), difficulty: td, head: format!("{:#x}", hash) }
    }

    /// Whether the checkpoint challenge is pending (Go `p.syncDrop != nil`).
    pub fn has_sync_drop(&self) -> bool {
        self.sync_drop.lock().unwrap().is_some()
    }

    pub fn set_sync_drop(&self, d: SyncDrop) {
        *self.sync_drop.lock().unwrap() = Some(d);
    }

    /// Go `p.syncDrop.Stop(); p.syncDrop = nil`; returns whether a timer was pending.
    pub fn stop_sync_drop(&self) -> bool {
        match self.sync_drop.lock().unwrap().take() {
            Some(d) => {
                d.stop();
                true
            }
            None => false,
        }
    }
}

struct Inner {
    /// Peers connected on the `eth` protocol
    peers: HashMap<String, Arc<EthPeer>>,
    /// Number of `snap` compatible peers for connection prioritization
    snap_peers: usize,
    /// Peers connected on `eth` waiting for their snap extension
    snap_wait: HashMap<String, oneshot::Sender<Arc<snap::Peer>>>,
    /// Peers connected on the `snap` protocol, but not yet on `eth`
    snap_pend: HashMap<String, Arc<snap::Peer>>,
    closed: bool,
}

/// Go `peerSet`: the collection of active peers currently participating in the `eth`
/// protocol, with or without the `snap` extension.
pub struct PeerSet {
    inner: Mutex<Inner>,
}

impl Default for PeerSet {
    fn default() -> Self {
        PeerSet::new()
    }
}

impl PeerSet {
    /// Go `newPeerSet`.
    pub fn new() -> PeerSet {
        PeerSet { inner: Mutex::new(Inner { peers: HashMap::new(), snap_peers: 0, snap_wait: HashMap::new(), snap_pend: HashMap::new(), closed: false }) }
    }

    /// Go `registerSnapExtension`: unblocks an already connected `eth` peer waiting for its
    /// `snap` extension, or if no such peer exists, tracks the extension for the time being
    /// until the `eth` main protocol starts looking for it.
    pub fn register_snap_extension(&self, peer: Arc<snap::Peer>) -> Result<(), PeerSetError> {
        // Reject the peer if it advertises `snap` without `eth` as `snap` is only a satellite
        // protocol meaningful with the chain selection of `eth`
        let versions: Vec<u64> = eth::PROTOCOL_VERSIONS.iter().map(|v| *v as u64).collect();
        if !peer.peer.running_cap(eth::PROTOCOL_NAME, &versions) {
            return Err(PeerSetError::SnapWithoutEth);
        }
        // Ensure nobody can double connect
        let mut g = self.inner.lock().unwrap();

        let id = peer.id().to_string();
        if g.peers.contains_key(&id) {
            return Err(PeerSetError::AlreadyRegistered); // avoid connections with the same id as existing ones
        }
        if g.snap_pend.contains_key(&id) {
            return Err(PeerSetError::AlreadyRegistered); // avoid connections with the same id as pending ones
        }
        // Inject the peer into an `eth` counterpart is available, otherwise save for later
        if let Some(wait) = g.snap_wait.remove(&id) {
            let _ = wait.send(peer);
            return Ok(());
        }
        g.snap_pend.insert(id, peer);
        Ok(())
    }

    /// Go `waitSnapExtension`: blocks until all satellite protocols are connected and tracked
    /// by the peerset.
    pub async fn wait_snap_extension(&self, peer: &EthProtoPeer) -> Result<Option<Arc<snap::Peer>>, PeerSetError> {
        // If the peer does not support a compatible `snap`, don't wait
        let versions: Vec<u64> = snap::PROTOCOL_VERSIONS.iter().map(|v| *v as u64).collect();
        if !peer.peer.running_cap(snap::PROTOCOL_NAME, &versions) {
            return Ok(None);
        }
        // Ensure nobody can double connect
        let id = peer.id().to_string();
        let rx = {
            let mut g = self.inner.lock().unwrap();

            if g.peers.contains_key(&id) {
                return Err(PeerSetError::AlreadyRegistered); // avoid connections with the same id as existing ones
            }
            if g.snap_wait.contains_key(&id) {
                return Err(PeerSetError::AlreadyRegistered); // avoid connections with the same id as pending ones
            }
            // If `snap` already connected, retrieve the peer from the pending set
            if let Some(snap) = g.snap_pend.remove(&id) {
                return Ok(Some(snap));
            }
            // Otherwise wait for `snap` to connect concurrently
            let (tx, rx) = oneshot::channel();
            g.snap_wait.insert(id.clone(), tx);
            rx
        };
        // Go leaves the `snapWait` entry behind if this goroutine never returns; here the entry
        // is removed if the waiting task is dropped.
        struct Guard<'a>(&'a PeerSet, String);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.inner.lock().unwrap().snap_wait.remove(&self.1);
            }
        }
        let _guard = Guard(self, id);
        match rx.await {
            Ok(p) => Ok(Some(p)),
            // The sender is only dropped together with the peer set
            Err(_) => Err(PeerSetError::Closed),
        }
    }

    /// Go `registerPeer`: injects a new `eth` peer into the working set, or returns an error
    /// if the peer is already known.
    pub fn register_peer(&self, peer: Arc<EthProtoPeer>, ext: Option<Arc<snap::Peer>>) -> Result<(), PeerSetError> {
        // Start tracking the new peer
        let mut g = self.inner.lock().unwrap();

        if g.closed {
            return Err(PeerSetError::Closed);
        }
        let id = peer.id().to_string();
        if g.peers.contains_key(&id) {
            return Err(PeerSetError::AlreadyRegistered);
        }
        if ext.is_some() {
            g.snap_peers += 1;
        }
        g.peers.insert(id, Arc::new(EthPeer::new(peer, ext)));
        Ok(())
    }

    /// Go `registerQPeer`: injects a new `qlight` peer into the working set, or returns an error
    /// if the peer is already known.
    pub fn register_q_peer(&self, peer: Arc<crate::protocols::qlight::Peer>) -> Result<(), PeerSetError> {
        // Start tracking the new peer
        let mut g = self.inner.lock().unwrap();

        if g.closed {
            return Err(PeerSetError::Closed);
        }
        let id = peer.id().to_string();
        if g.peers.contains_key(&id) {
            return Err(PeerSetError::AlreadyRegistered);
        }
        let mut eth = EthPeer::new(peer.eth_peer.clone(), None);
        eth.qlight = Some(peer);
        g.peers.insert(id, Arc::new(eth));
        Ok(())
    }

    /// Go `UpdateTokenForRunningQPeers`: sends the new token to every `qlight` peer (the first
    /// failure ends the loop). Go holds the set's lock while sending; here the peers are
    /// snapshotted first.
    pub async fn update_token_for_running_q_peers(&self, token: &str) -> Result<(), String> {
        let peers: Vec<Arc<EthPeer>> = self.inner.lock().unwrap().peers.values().cloned().collect();
        for p in peers {
            if let Some(q) = &p.qlight {
                q.send_new_auth_token(token).await.map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    /// Go `qlightPeersWithoutBlock`: the `qlight` peers that do not have the given block in
    /// their set of known hashes (Go dereferences `p.qlight` of every peer; the server's set
    /// only holds `qlight` peers).
    pub fn qlight_peers_without_block(&self, hash: &Hash) -> Vec<Arc<EthPeer>> {
        let g = self.inner.lock().unwrap();
        g.peers.values().filter(|p| p.qlight.as_ref().map_or(false, |q| !q.known_block(hash))).cloned().collect()
    }

    /// Go `unregisterPeer`: removes a remote peer from the active set, disabling any further
    /// actions to/from that particular entity.
    pub fn unregister_peer(&self, id: &str) -> Result<(), PeerSetError> {
        let mut g = self.inner.lock().unwrap();

        let peer = g.peers.remove(id).ok_or(PeerSetError::NotRegistered)?;
        if peer.snap_ext.is_some() {
            g.snap_peers -= 1;
        }
        Ok(())
    }

    /// Go `peer`: retrieves the registered peer with the given id.
    pub fn peer(&self, id: &str) -> Option<Arc<EthPeer>> {
        self.inner.lock().unwrap().peers.get(id).cloned()
    }

    /// Go `peersWithoutBlock`: retrieves a list of peers that do not have a given block in
    /// their set of known hashes so it might be propagated to them.
    pub fn peers_without_block(&self, hash: &Hash) -> Vec<Arc<EthPeer>> {
        let g = self.inner.lock().unwrap();
        g.peers.values().filter(|p| !p.peer.known_block(hash)).cloned().collect()
    }

    /// Go `peersWithoutTransaction`: retrieves a list of peers that do not have a given
    /// transaction in their set of known hashes.
    pub fn peers_without_transaction(&self, hash: &Hash) -> Vec<Arc<EthPeer>> {
        let g = self.inner.lock().unwrap();
        g.peers.values().filter(|p| !p.peer.known_transaction(hash)).cloned().collect()
    }

    /// Go `len`: the current number of `eth` peers in the set. Since the `snap` peers are tied
    /// to the existence of an `eth` connection, that will always be a subset of `eth`.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Go `snapLen`: the current number of `snap` peers in the set.
    pub fn snap_len(&self) -> usize {
        self.inner.lock().unwrap().snap_peers
    }

    /// Go `peerWithHighestTD`: retrieves the known peer with the currently highest total
    /// difficulty.
    pub fn peer_with_highest_td(&self) -> Option<Arc<EthProtoPeer>> {
        let g = self.inner.lock().unwrap();
        let mut best: Option<(Arc<EthProtoPeer>, U256)> = None;
        for p in g.peers.values() {
            let (_, td) = p.peer.head();
            if best.as_ref().map_or(true, |(_, b)| td > *b) {
                best = Some((p.peer.clone(), td));
            }
        }
        best.map(|(p, _)| p)
    }

    /// Go `FindPeers` helper: a snapshot of all registered peers.
    pub fn all(&self) -> Vec<Arc<EthPeer>> {
        self.inner.lock().unwrap().peers.values().cloned().collect()
    }

    /// Go `close`: disconnects all peers.
    pub async fn close(&self) {
        let peers = {
            let mut g = self.inner.lock().unwrap();
            g.closed = true;
            g.peers.values().cloned().collect::<Vec<_>>()
        };
        for p in peers {
            p.peer.peer.disconnect(DiscReason::DiscQuitting).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_have_go_texts() {
        assert_eq!(PeerSetError::Closed.to_string(), "peerset closed");
        assert_eq!(PeerSetError::AlreadyRegistered.to_string(), "peer already registered");
        assert_eq!(PeerSetError::NotRegistered.to_string(), "peer not registered");
        assert_eq!(PeerSetError::SnapWithoutEth.to_string(), "peer connected on snap without compatible eth support");
    }

    #[test]
    fn big_ints_marshal_as_json_numbers() {
        assert_eq!(big_json(&U256::from(131072u64)).to_string(), "131072");
    }

    #[tokio::test(start_paused = true)]
    async fn sync_drop_fires_unless_stopped() {
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = fired.clone();
        let _d1 = SyncDrop::start(Duration::from_secs(15), async move {
            f.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let f = fired.clone();
        let d2 = SyncDrop::start(Duration::from_secs(15), async move {
            f.fetch_add(10, std::sync::atomic::Ordering::SeqCst);
        });
        d2.stop();
        tokio::time::sleep(Duration::from_secs(16)).await;
        assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
