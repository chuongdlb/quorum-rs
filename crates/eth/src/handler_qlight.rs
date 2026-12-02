//! Port of `eth/handler_qlight_client.go` and `eth/handler_qlight_server.go`: the protocol manager
//! of the Quorum light client and of the light server.
//!
//! Go builds both on the regular `handler` struct with the unused members left nil; here the
//! regular [`Handler`] is used the same way, with the role set by [`Handler::new_qlight_client`] or
//! [`Handler::new_qlight_server`]. The pieces of a role that Go leaves nil are simply never
//! started.
//!
//! # Wiring for the node (what `eth/backend.go` and `cmd/geth/config.go` do)
//!
//! **Client (`--qlight.client`, full sync only, no mining)**
//! 1. `cache = quorum_qlight::ClientCache::new(db, caching_proxy)` where `caching_proxy` is an
//!    `Arc<quorum_private::qlightptm::CachingProxyTxManager>`; install the same object as the
//!    private transaction manager (`quorum_private::set_p(Some(..))`) and give it the RPC client
//!    of `--qlight.client.serverNodeRPC` (`set_rpc_client_caller`), with `.with_psi(psi)` and, when
//!    the token is enabled, `.with_http_credentials(..)` backed by `TokenHolder::http_credentials_provider`.
//! 2. `chain.set_private_state_root_hash_validator(Some(cache.clone()))`.
//! 3. `tokens = quorum_qlight::TokenHolder::new(psi)` + `set_current_token(value)` when
//!    `--qlight.client.token.enabled` (otherwise pass `None`; the `client-security-plugin`
//!    strategy is not supported).
//! 4. `h = Handler::new_qlight_client(config, QLightClientConfig { psi, private_client_cache: cache, token_holder })`,
//!    then `h.start_qlight_client()`. The protocols of the p2p server are
//!    `h.qlight_client_protocols(dns_iterator)` (not `Handler::protocols`).
//! 5. p2p server: `max_peers = 1`, no listener, `static_nodes = [serverNode]`, `new_transport =
//!    qlight_transport::new_qlight_client_transport`; with `--qlight.tls` call
//!    `qlight_transport::set_qlight_tls_config(Some(quorum_qlight::new_tls_config(&TlsConfig { ca_cert_file_name, cert_file_name, key_file_name, server_name: <IP of serverNode>, cipher_suites, .. })?.into_p2p()))`
//!    before the server starts.
//! 6. RPC namespace `qlight` (version 1.0, private) only with token enabled and management
//!    `external`: `quorum_qlight::PrivateQLightApi::new(h.qlight_peer_updater(), Some(rpc_client)).service()`.
//! 7. Stop: `h.stop().await`, then the p2p server.
//!
//! **Server (`--qlight.server`)**: the node runs its normal [`Handler`] as usual, plus
//! 1. `qh = Handler::new_qlight_server(config, QLightServerConfig { auth_provider: quorum_qlight::new_auth_provider(psm, Some(auth_manager_provider)), private_block_data_resolver: quorum_qlight::new_private_block_data_resolver(psm, ptm) })`
//!    with the same chain, pool and database as the main handler;
//! 2. `qh.start_qlight_server(qlight_max_peers).await` (also initializes the auth provider);
//! 3. a second p2p server (its own port, `--qlight.server.p2p.maxpeers`, netrestrict, optional
//!    permissioning via `set_is_node_permissioned`) with `protocols = qh.qlight_server_protocols(dns_iterator)`
//!    and `new_transport = qlight_transport::new_qlight_server_transport`; with `--qlight.tls`
//!    `set_qlight_tls_config(Some(new_tls_config(&TlsConfig { cert_file_name, key_file_name, client_ca_cert_file_name, client_auth, cipher_suites, .. })?.into_p2p()))`;
//! 4. stop order (Go `Ethereum.Stop`): `qh.stop().await`, the qlight p2p server, then the main
//!    handler and the main p2p server.
//!
//! The TLS configuration is a process-wide setting (as in Go), a node is either client or server.
//!
//! # Differences to Go:
//! * the client unregisters its peer (peer set, downloader, transaction fetcher) when the
//!   connection ends. Go's `defer h.removePeer(peer.ID())` only requests a disconnection, so the
//!   peer stays in the set and, with `maxPeers = 1`, the client can never connect to its server
//!   again (see the hand-back notes).

use crate::handler::{short_id, Handler, HandlerConfig, WaitGuard};
use crate::protocols::eth::{self as ethp, Backend as EthBackendTrait, Packet, Peer as EthProtoPeer, MAX_BODIES_SERVE, SOFT_RESPONSE_LIMIT};
use crate::protocols::qlight::{self as qp, Backend as QBackend, Handler as QRunHandler, Peer as QPeer, QPacket};
use quorum_common::{bytes_to_encrypted_payload_hash, Hash};
use quorum_core::events::ChainHeadEvent;
use quorum_core::feed::Subscription;
use quorum_core::forkid;
use quorum_p2p::peer_error::{DiscReason, Error, Result};
use quorum_p2p::util::BoxFuture;
use quorum_qlight::{AuthProvider, BlockPrivateData, PrivateBlockDataResolver, PrivateClientCache, RunningPeerAuthUpdater, TokenHolder};
use quorum_types::{Block, Transaction};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The qlight client settings of Go's `handlerConfig` (`psi`, `privateClientCache`, `tokenHolder`).
pub struct QLightClientConfig {
    pub psi: String,
    pub private_client_cache: Arc<dyn PrivateClientCache>,
    /// Go: possibly nil (a client without token, `--qlight.client.token.enabled` off)
    pub token_holder: Option<Arc<TokenHolder>>,
}

/// The qlight server settings of Go's `handlerConfig` (`authProvider`, `privateBlockDataResolver`).
pub struct QLightServerConfig {
    pub auth_provider: Arc<dyn AuthProvider>,
    pub private_block_data_resolver: Arc<dyn PrivateBlockDataResolver>,
}

/// The client role of a [`Handler`].
pub struct QLightClient {
    psi: String,
    private_client_cache: Arc<dyn PrivateClientCache>,
    token_holder: Option<Arc<TokenHolder>>,
}

/// The server role of a [`Handler`].
pub struct QLightServer {
    auth_provider: Arc<dyn AuthProvider>,
    resolver: Arc<dyn PrivateBlockDataResolver>,
    head_sub: Mutex<Option<Subscription<ChainHeadEvent>>>,
}

impl QLightServer {
    pub(crate) fn unsubscribe_head(&self) {
        if let Some(s) = self.head_sub.lock().unwrap().take() {
            s.unsubscribe();
        }
    }
}

/// Go `qlightClientHandler` / `qlightServerHandler`: the `qlight.Backend` of a [`Handler`].
#[derive(Clone)]
pub struct QLightBackend(pub Arc<Handler>);

/// Wraps the peer set as Go's `RunningPeerAuthUpdater` (the token holder's and the RPC API's
/// handle on the running peers).
pub struct PeerSetUpdater(pub Arc<Handler>);

#[async_trait::async_trait]
impl RunningPeerAuthUpdater for PeerSetUpdater {
    async fn update_token_for_running_q_peers(&self, token: &str) -> std::result::Result<(), String> {
        self.0.peers.update_token_for_running_q_peers(token).await
    }
}

impl Handler {
    /// Go `newQLightClientHandler`.
    pub fn new_qlight_client(config: HandlerConfig, q: QLightClientConfig) -> Result<Arc<Handler>> {
        let h = Handler::new(config)?;
        let _ = h.qlight_client.set(QLightClient { psi: q.psi, private_client_cache: q.private_client_cache, token_holder: q.token_holder.clone() });
        // Go: `eth.qlightTokenHolder.SetPeerUpdater(eth.handler.peers)`
        if let Some(t) = &q.token_holder {
            t.set_peer_updater(Arc::new(PeerSetUpdater(h.clone())));
        }
        Ok(h)
    }

    /// Go `newQLightServerHandler`.
    pub fn new_qlight_server(config: HandlerConfig, q: QLightServerConfig) -> Result<Arc<Handler>> {
        let h = Handler::new(config)?;
        let _ = h.qlight_server.set(QLightServer { auth_provider: q.auth_provider, resolver: q.private_block_data_resolver, head_sub: Mutex::new(None) });
        Ok(h)
    }

    /// The handle on the running qlight peers for the `qlight` RPC API (`NewPrivateQLightAPI(s.handler.peers, ..)`).
    pub fn qlight_peer_updater(self: &Arc<Self>) -> Arc<dyn RunningPeerAuthUpdater> {
        Arc::new(PeerSetUpdater(self.clone()))
    }

    /// The `qlight` client protocols (Go `qlightproto.MakeProtocolsClient`, what
    /// `Ethereum.Protocols()` returns for a client).
    pub fn qlight_client_protocols(self: &Arc<Self>, dnsdisc: Option<Arc<dyn quorum_p2p::enode::NodeIterator>>) -> Vec<quorum_p2p::protocol::Protocol> {
        qp::make_protocols_client(Arc::new(QLightBackend(self.clone())), self.network_id, dnsdisc)
    }

    /// The `qlight` server protocols (Go `Ethereum.QProtocols()`, registered on the second p2p server).
    pub fn qlight_server_protocols(self: &Arc<Self>, dnsdisc: Option<Arc<dyn quorum_p2p::enode::NodeIterator>>) -> Vec<quorum_p2p::protocol::Protocol> {
        qp::make_protocols_server(Arc::new(QLightBackend(self.clone())), self.network_id, dnsdisc)
    }

    /// Go `StartQLightClient`.
    pub fn start_qlight_client(self: &Arc<Self>) {
        self.max_peers.store(1, Ordering::SeqCst);
        // Quorum
        if self.raft_mode {
            // We set this immediately in raft mode to make sure the miner never drops incoming
            // txes. Raft mode doesn't use the fetcher or downloader, and so this would never be
            // set otherwise.
            self.accept_txs.store(1, Ordering::SeqCst);
        }
        // End Quorum

        // start sync handlers
        let h = self.clone();
        let rx = self.peer_event_rx.lock().unwrap().take().expect("handler started twice");
        self.tasks.lock().unwrap().push(tokio::spawn(async move { h.chain_sync_loop(rx).await }));
    }

    /// Go `StartQLightServer`.
    pub async fn start_qlight_server(self: &Arc<Self>, max_peers: usize) {
        self.max_peers.store(max_peers, Ordering::SeqCst);
        let server = self.qlight_server.get().expect("not a qlight server handler");
        {
            let mut tasks = self.tasks.lock().unwrap();
            if let Some((rx, sub)) = self.txpool.subscribe_new_txs_event() {
                *self.txs_sub.lock().unwrap() = Some(sub);
                let h = self.clone();
                tasks.push(tokio::task::spawn_blocking(move || h.tx_broadcast_loop(rx)));
            }
            // broadcast mined blocks
            if let Some((rx, sub)) = self.chain.subscribe_chain_head_event() {
                *server.head_sub.lock().unwrap() = Some(sub);
                let h = self.clone();
                tasks.push(tokio::task::spawn_blocking(move || h.new_block_broadcast_loop(rx)));
            }
        }
        // Go ignores the error
        if let Err(e) = server.auth_provider.initialize().await {
            quorum_log::debug!("QLight auth provider initialization failed", "err" => e);
        }
    }

    /// Go `newBlockBroadcastLoop`.
    fn new_block_broadcast_loop(self: Arc<Self>, rx: std::sync::mpsc::Receiver<ChainHeadEvent>) {
        while let Ok(ev) = rx.recv() {
            quorum_log::debug!("Announcing block to peers", "number" => ev.block.number_u64(), "hash" => format!("{:#x}", ev.block.hash()), "td" => ev.block.difficulty().to_string());
            self.broadcast_block_ql_server(&ev.block);
        }
    }

    /// Go `BroadcastBlockQLServer`.
    pub fn broadcast_block_ql_server(&self, block: &Arc<Block>) {
        let Some(server) = self.qlight_server.get() else { return };
        let hash = block.hash();
        let peers = self.peers.qlight_peers_without_block(&hash);

        // Calculate the TD of the block (it's not imported yet, so block.Td is not valid)
        let n = block.number_u64().wrapping_sub(1);
        let td = match self.chain.get_block(&block.parent_hash(), n) {
            Some(_) => block.difficulty() + self.chain.get_td(&block.parent_hash(), n).unwrap_or_default(),
            None => {
                quorum_log::error!("Propagating dangling block", "number" => block.number_u64(), "hash" => format!("{:#x}", hash));
                return;
            }
        };
        // Send the block to a subset of our peers
        for peer in &peers {
            let Some(q) = &peer.qlight else { continue };
            quorum_log::info!("Preparing new block private data");
            let bpd = match server.resolver.prepare_block_private_data(block, &q.qlight_psi()) {
                Ok(b) => b,
                Err(e) => {
                    quorum_log::error!("Unable to prepare private data for block", "number" => block.number_u64(), "hash" => format!("{:#x}", hash), "err" => e, "psi" => q.qlight_psi());
                    return;
                }
            };
            quorum_log::info!("Private transactions data", "is nil" => bpd.is_none());
            q.async_send_new_block(block.clone(), td, bpd);
        }
        quorum_log::trace!("Propagated block", "hash" => format!("{:#x}", hash), "recipients" => peers.len());
    }

    /// Go `removeQLightServerPeer`: unregisters a peer from the set of tracked peers and closes
    /// the network connection to it.
    pub(crate) async fn remove_qlight_server_peer(&self, id: &str) {
        let Some(peer) = self.peers.peer(id) else {
            quorum_log::error!("Ethereum peer removal failed", "peer" => short_id(id), "err" => crate::peerset::PeerSetError::NotRegistered.to_string());
            return;
        };
        quorum_log::debug!("Removing QLight server peer", "peer" => short_id(id), "snap" => peer.snap_ext.is_some());
        if let Err(e) = self.peers.unregister_peer(id) {
            quorum_log::error!("Ethereum peer removal failed", "peer" => short_id(id), "err" => e.to_string());
        }
        // Hard disconnect at the networking layer
        peer.peer.peer.disconnect(DiscReason::DiscUselessPeer).await;
    }

    /// Go `runQLightClientPeer`: registers a qlight peer into the peerset, adds it to various
    /// subsistems and starts handling messages.
    pub async fn run_qlight_client_peer(self: &Arc<Self>, peer: Arc<QPeer>, handler: QRunHandler) -> Result<()> {
        let client = self.qlight_client.get().ok_or_else(|| Error::msg("not a qlight client handler"))?;
        // If the peer has a `snap` extension, wait for it to connect so we can have a uniform
        // initialization/teardown mechanism
        let snap = match self.peers.wait_snap_extension(&peer.eth_peer).await {
            Ok(s) => s,
            Err(e) => {
                quorum_log::error!("Snapshot extension barrier failed", "peer" => short_id(peer.id()), "err" => e.to_string());
                return Err(e.into());
            }
        };
        // TODO(karalabe): Not sure why this is needed
        if !self.handle_peer_event().await {
            return Err(Error::Disc(DiscReason::DiscQuitting));
        }
        let _peer_wg: WaitGuard = self.peer_wg.add();

        // Execute the Ethereum handshake
        let genesis = self.chain.genesis();
        let head = self.chain.current_header();
        let hash = head.hash();
        let number = ethp::header_number(&head);
        let td = self.chain.get_td(&hash, number).unwrap_or_default();
        let fork_id = forkid::new_id(self.chain.config(), &genesis.hash(), ethp::header_number(&self.chain.current_header()));
        if let Err(e) = peer.eth_peer.handshake(self.network_id, td, hash, genesis.hash(), fork_id, &self.fork_filter).await {
            quorum_log::debug!("Ethereum handshake failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            // Quorum: signal the subprotocol to exit its `Run` method
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e);
        }

        quorum_log::info!("QLight attempting handshake");
        let token = quorum_qlight::current_token_of(&client.token_holder);
        if let Err(e) = peer.qlight_handshake(false, &client.psi, &token).await {
            quorum_log::debug!("QLight handshake failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            quorum_log::info!("QLight handshake failed", "err" => e.to_string());
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e);
        }

        quorum_log::debug!("QLight handshake result for peer", "peer" => peer.id().to_string(), "server" => peer.qlight_server(), "psi" => peer.qlight_psi(), "token" => peer.qlight_token());
        quorum_log::info!("QLight handshake result for peer", "peer" => peer.id().to_string(), "server" => peer.qlight_server(), "psi" => peer.qlight_psi(), "token" => peer.qlight_token());
        // if we're not connected to a qlight server - disconnect the peer
        if !peer.qlight_server() {
            quorum_log::debug!("QLight connected to a non server peer. Disconnecting.", "peer" => short_id(peer.id()));
            peer.peer.eth_peer_disconnected.try_send();
            return Err(Error::msg("connected to a non server peer"));
        }

        let mut reject = false; // reserved peer slots
        if self.snap_sync.load(Ordering::SeqCst) == 1 && snap.is_none() {
            // If we are running snap-sync, we want to reserve roughly half the peer slots for
            // peers supporting the snap protocol. The logic here is; we only allow up to 5 more
            // non-snap peers than snap-peers.
            let (all, snp) = (self.peers.len(), self.peers.snap_len());
            if all > snp + 5 + snp {
                reject = true;
            }
        }
        // Ignore maxPeers if this is a trusted peer
        if !peer.peer.info().network.trusted && (reject || self.peers.len() >= self.max_peers.load(Ordering::SeqCst)) {
            return Err(Error::Disc(DiscReason::DiscTooManyPeers));
        }
        quorum_log::debug!("Ethereum peer connected", "peer" => short_id(peer.id()), "name" => peer.peer.name());

        // Register the peer locally
        if let Err(e) = self.peers.register_q_peer(peer.clone()) {
            quorum_log::error!("Ethereum peer registration failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e.into());
        }
        // Deviation from Go (see the module documentation): unregister when the connection ends
        struct Unregister(Arc<Handler>, String);
        impl Drop for Unregister {
            fn drop(&mut self) {
                self.0.unregister_peer(&self.1);
            }
        }
        let _unregister = Unregister(self.clone(), peer.id().to_string());

        let p = match self.peers.peer(peer.id()) {
            Some(p) => p,
            None => return Err(Error::msg("peer dropped during handling")),
        };
        // Register the peer in the downloader. If the downloader considers it banned, we disconnect
        if let Err(e) = self.downloader.register_peer(peer.id(), peer.version(), peer.eth_peer.clone()) {
            quorum_log::error!("Failed to register peer in eth syncer", "peer" => short_id(peer.id()), "err" => e.to_string());
            return Err(Error::msg(e.to_string()));
        }
        if let Some(snap) = &snap {
            if let Err(e) = self.downloader.snap_syncer.register(snap.clone()) {
                quorum_log::error!("Failed to register peer in snap syncer", "peer" => short_id(peer.id()), "err" => e.as_str());
                return Err(Error::msg(e));
            }
        }
        self.handle_peer_event().await;

        // Propagate existing transactions. new transactions appearing after this will be sent
        // via broadcasts.
        self.sync_transactions(&peer.eth_peer).await;

        // If we have a trusted CHT, reject all peers below that (avoid fast sync eclipse)
        struct StopSyncDrop(Arc<crate::peerset::EthPeer>);
        impl Drop for StopSyncDrop {
            fn drop(&mut self) {
                self.0.stop_sync_drop();
            }
        }
        let mut _sync_drop_guard = None;
        if self.checkpoint_hash != Hash::default() {
            // Request the peer's checkpoint header for chain height/weight validation
            peer.eth_peer.request_headers_by_number(self.checkpoint_number, 1, 0, false).await?;
            // Start a timer to disconnect if the peer doesn't reply in time
            let (h, id, ep) = (self.clone(), peer.id().to_string(), peer.eth_peer.clone());
            p.set_sync_drop(crate::peerset::SyncDrop::start(Duration::from_millis(self.sync_challenge_timeout_ms.load(Ordering::SeqCst)), async move {
                quorum_log::warn!("Checkpoint challenge timed out, dropping", "peer" => short_id(&id), "addr" => format!("{:?}", ep.peer.remote_addr()), "type" => ep.peer.name());
                h.remove_peer(&id).await;
            }));
            // Make sure it's cleaned up if the peer dies off
            _sync_drop_guard = Some(StopSyncDrop(p.clone()));
        }
        // If we have any explicit authorized block hashes, request them
        for number in self.authorization_list.keys() {
            peer.eth_peer.request_headers_by_number(*number, 1, 0, false).await?;
        }

        // Quorum notify other subprotocols that the eth peer is ready, and has been added to the
        // peerset.
        peer.peer.eth_peer_registered.try_send();
        // Quorum

        // Handle incoming messages until the connection is torn down
        handler(peer).await
    }

    /// Go `runQLightServerPeer`.
    pub async fn run_qlight_server_peer(self: &Arc<Self>, peer: Arc<QPeer>, handler: QRunHandler) -> Result<()> {
        let server = self.qlight_server.get().ok_or_else(|| Error::msg("not a qlight server handler"))?;
        let _peer_wg: WaitGuard = self.peer_wg.add();

        // Execute the Ethereum handshake
        let genesis = self.chain.genesis();
        let head = self.chain.current_header();
        let hash = head.hash();
        let number = ethp::header_number(&head);
        let td = self.chain.get_td(&hash, number).unwrap_or_default();
        let fork_id = forkid::new_id(self.chain.config(), &genesis.hash(), ethp::header_number(&self.chain.current_header()));
        if let Err(e) = peer.eth_peer.handshake(self.network_id, td, hash, genesis.hash(), fork_id, &self.fork_filter).await {
            quorum_log::debug!("Ethereum handshake failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e);
        }

        quorum_log::info!("QLight attempting handshake");
        if let Err(e) = peer.qlight_handshake(true, "", "").await {
            quorum_log::debug!("QLight handshake failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            quorum_log::info!("QLight handshake failed", "err" => e.to_string());
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e);
        }

        quorum_log::debug!("QLight handshake result for peer", "peer" => peer.id().to_string(), "server" => peer.qlight_server(), "psi" => peer.qlight_psi(), "token" => peer.qlight_token());
        quorum_log::info!("QLight handshake result for peer", "peer" => peer.id().to_string(), "server" => peer.qlight_server(), "psi" => peer.qlight_psi(), "token" => peer.qlight_token());
        // if we're connected to a qlight server - disconnect the peer
        if peer.qlight_server() {
            quorum_log::debug!("QLight server connected to a server peer. Disconnecting.", "peer" => short_id(peer.id()));
            peer.peer.eth_peer_disconnected.try_send();
            return Err(Error::msg("connected to a server peer"));
        }

        // Ignore maxPeers if this is a trusted peer
        if !peer.peer.info().network.trusted && self.peers.len() >= self.max_peers.load(Ordering::SeqCst) {
            return Err(Error::Disc(DiscReason::DiscTooManyPeers));
        }
        quorum_log::debug!("Ethereum peer connected", "peer" => short_id(peer.id()), "name" => peer.peer.name());

        if let Err(e) = server.auth_provider.authorize(&peer.qlight_token(), &peer.qlight_psi()).await {
            quorum_log::error!("Auth error", "peer" => short_id(peer.id()), "err" => e);
            return Err(Error::Disc(DiscReason::DiscAuthError));
        }

        // Register the peer locally
        if let Err(e) = self.peers.register_q_peer(peer.clone()) {
            quorum_log::error!("Ethereum peer registration failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            peer.peer.eth_peer_disconnected.try_send();
            return Err(e.into());
        }
        struct Remove(Arc<Handler>, String);
        impl Drop for Remove {
            fn drop(&mut self) {
                let (h, id) = (self.0.clone(), self.1.clone());
                let rt = h.rt.clone();
                rt.spawn(async move { h.remove_qlight_server_peer(&id).await });
            }
        }
        let _remove = Remove(self.clone(), peer.id().to_string());

        // start periodic auth checks
        {
            let (auth, p2) = (server.auth_provider.clone(), peer.clone());
            let f: qp::PeriodicAuthFunc = Arc::new(move || {
                let (auth, p) = (auth.clone(), p2.clone());
                Box::pin(async move { auth.authorize(&p.qlight_token(), &p.qlight_psi()).await })
            });
            *peer.periodic_auth_func.lock().unwrap() = Some(f);
            tokio::spawn(peer.clone().periodic_auth_check());
        }

        let p = match self.peers.peer(peer.id()) {
            Some(p) => p,
            None => return Err(Error::msg("peer dropped during handling")),
        };
        let _ = p;

        // Propagate existing transactions. new transactions appearing after this will be sent
        // via broadcasts.
        self.sync_transactions(&peer.eth_peer).await;

        // Quorum notify other subprotocols that the eth peer is ready, and has been added to the
        // peerset.
        peer.peer.eth_peer_registered.try_send();
        // Quorum

        // Handle incoming messages until the connection is torn down
        handler(peer).await
    }

    /// Go `updateCacheWithNonPartyTxData`.
    fn update_cache_with_non_party_tx_data(&self, transactions: &[Arc<Transaction>]) {
        let Some(client) = self.qlight_client.get() else { return };
        for tx in transactions {
            if tx.is_private() || tx.is_privacy_marker() {
                let tx_hash = bytes_to_encrypted_payload_hash(tx.data());
                client.private_client_cache.check_and_add_empty_entry(&tx_hash);
            }
        }
    }

    /// Go `handleBlockPrivateData`.
    fn handle_block_private_data(&self, data: Vec<BlockPrivateData>) -> Result<()> {
        let Some(client) = self.qlight_client.get() else { return Ok(()) };
        for b in &data {
            if let Err(e) = client.private_client_cache.add_private_block(b) {
                return Err(Error::msg(format!("Unable to handle private block data: {e}")));
            }
        }
        Ok(())
    }

    /// Go `qlightClientHandler.QHandle` and `qlightServerHandler.QHandle`.
    pub(crate) async fn q_handle(self: &Arc<Self>, peer: Arc<QPeer>, packet: QPacket) -> Result<()> {
        if self.qlight_server.get().is_some() {
            return match packet {
                QPacket::Eth(p @ (Packet::NewPooledTransactionHashes(_) | Packet::Transactions(_) | Packet::PooledTransactions(_))) => self.handle_packet(peer.eth_peer.clone(), p).await,
                QPacket::Eth(Packet::GetBlockBodies(q)) => self.handle_get_block_bodies(q.0, &peer).await,
                other => Err(Error::msg(format!("unexpected eth packet type: {}", other.name()))),
            };
        }
        // Consume any broadcasts and announces, forwarding the rest to the downloader
        match packet {
            QPacket::Eth(Packet::BlockHeaders(p)) => self.handle_packet(peer.eth_peer.clone(), Packet::BlockHeaders(p)).await,
            QPacket::Eth(Packet::BlockBodies(p)) => {
                let (txset, uncleset) = p.unpack();
                for txs in &txset {
                    self.update_cache_with_non_party_tx_data(txs);
                }
                self.handle_bodies(&peer.eth_peer, txset, uncleset).await
            }
            QPacket::Eth(p @ Packet::NewBlockHashes(_)) => self.handle_packet(peer.eth_peer.clone(), p).await,
            QPacket::Eth(Packet::NewBlock(p)) => {
                self.update_cache_with_non_party_tx_data(p.block.transactions());
                self.handle_block_broadcast(&peer.eth_peer, Arc::new(p.block.clone()), p.td).await
            }
            QPacket::BlockPrivateData(p) => self.handle_block_private_data(p.0),
            QPacket::Eth(p @ Packet::NewPooledTransactionHashes(_)) => self.handle_packet(peer.eth_peer.clone(), p).await,
            QPacket::Eth(Packet::Transactions(p)) => {
                self.update_cache_with_non_party_tx_data(&p.0);
                self.handle_packet(peer.eth_peer.clone(), Packet::Transactions(p)).await
            }
            QPacket::Eth(p @ Packet::PooledTransactions(_)) => self.handle_packet(peer.eth_peer.clone(), p).await,
            other => Err(Error::msg(format!("unexpected eth packet type: {}", other.name()))),
        }
    }

    /// Go `handleGetBlockBodies` of the server.
    async fn handle_get_block_bodies(self: &Arc<Self>, query: Vec<Hash>, peer: &Arc<QPeer>) -> Result<()> {
        let server = self.qlight_server.get().ok_or_else(|| Error::msg("not a qlight server handler"))?;
        let (chain, resolver, psi) = (self.chain.clone(), server.resolver.clone(), peer.qlight_psi());
        // the resolver talks to the private transaction manager synchronously
        let answered = tokio::task::spawn_blocking(move || answer_get_block_bodies_query(&chain, &*resolver, &query, &psi)).await.map_err(|e| Error::msg(e.to_string()))?;
        let (public, private) = answered?;
        if !private.is_empty() {
            if let Err(e) = peer.send_block_private_data(private).await {
                quorum_log::info!("Error occurred while sending private data msg", "err" => e.to_string());
                return Err(e);
            }
        }
        peer.eth_peer.send_block_bodies_rlp(public).await
    }
}

/// Go `answerGetBlockBodiesQuery`.
fn answer_get_block_bodies_query(chain: &quorum_core::blockchain::BlockChain, resolver: &dyn PrivateBlockDataResolver, query: &[Hash], psi: &str) -> Result<(Vec<Vec<u8>>, Vec<BlockPrivateData>)> {
    // Gather blocks until the fetch or network limits is reached
    let mut bytes = 0usize;
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let mut block_private_datas: Vec<BlockPrivateData> = Vec::new();
    for (lookups, hash) in query.iter().enumerate() {
        if bytes >= SOFT_RESPONSE_LIMIT || bodies.len() >= MAX_BODIES_SERVE || lookups >= 2 * MAX_BODIES_SERVE {
            break;
        }
        if let Some(block) = chain.get_block_by_hash(hash) {
            match resolver.prepare_block_private_data(&block, psi) {
                Err(e) => return Err(Error::msg(format!("Unable to produce block private transaction data {:#x}: {}", hash, e))),
                Ok(Some(bpd)) => block_private_datas.push(bpd),
                Ok(None) => {}
            }
            // TODO qlight - add soft limits for block private data as well
        }
        if let Some(data) = chain.get_body_rlp(hash) {
            if !data.is_empty() {
                bytes += data.len();
                bodies.push((*data).clone());
            }
        }
    }
    Ok((bodies, block_private_datas))
}

impl QBackend for QLightBackend {
    fn eth(&self) -> Arc<dyn EthBackendTrait> {
        Arc::new(crate::handler::EthBackend(self.0.clone()))
    }

    fn run_q_peer(&self, peer: Arc<QPeer>, handler: QRunHandler) -> BoxFuture<'_, Result<()>> {
        let h = self.0.clone();
        Box::pin(async move {
            if h.qlight_server.get().is_some() {
                h.run_qlight_server_peer(peer, handler).await
            } else {
                h.run_qlight_client_peer(peer, handler).await
            }
        })
    }

    fn q_handle(&self, peer: Arc<QPeer>, packet: QPacket) -> BoxFuture<'_, Result<()>> {
        let h = self.0.clone();
        Box::pin(async move { h.q_handle(peer, packet).await })
    }
}

#[allow(dead_code)]
fn _assert_types(_: &EthProtoPeer) {}
