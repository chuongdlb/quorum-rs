//! Port of `eth/downloader/api.go`: `PublicDownloaderAPI`, the `eth_subscribe("syncing")`
//! subscription. Go's API runs one event loop on the global event mux and broadcasts to the
//! installed subscriptions; here each subscription listens to the downloader's feed itself (the
//! same notifications, in the same order, to every subscriber).
//!
//! Wiring (the node's APIs, namespace `eth`, public):
//! `PublicDownloaderApi::new(downloader.clone()).service()`.

use super::downloader::{Downloader, SyncProgress};
use super::types::Event;
use quorum_rpc::{CallContext, Error, Service};
use serde::Serialize;
use std::sync::Arc;

/// Go `PublicDownloaderAPI`.
#[derive(Clone)]
pub struct PublicDownloaderApi {
    d: Arc<Downloader>,
}

/// Go `ethereum.SyncProgress` marshalled by `encoding/json` (no tags: the Go field names, in
/// the order of the struct).
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct SyncProgressJson {
    pub starting_block: u64,
    pub current_block: u64,
    pub highest_block: u64,
    pub pulled_states: u64,
    pub known_states: u64,
}

impl From<&SyncProgress> for SyncProgressJson {
    fn from(p: &SyncProgress) -> Self {
        SyncProgressJson { starting_block: p.starting_block, current_block: p.current_block, highest_block: p.highest_block, pulled_states: p.pulled_states, known_states: p.known_states }
    }
}

/// Go `SyncingResult`: `{"syncing": true, "status": <progress>}`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncingResult {
    pub syncing: bool,
    pub status: SyncProgressJson,
}

/// What a subscriber receives: the result when a sync starts, `false` when it is done or failed.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(untagged)]
pub enum SyncNotification {
    Syncing(SyncingResult),
    NotSyncing(bool),
}

impl PublicDownloaderApi {
    /// Go `NewPublicDownloaderAPI`.
    pub fn new(d: Arc<Downloader>) -> PublicDownloaderApi {
        PublicDownloaderApi { d }
    }

    /// Go `eventLoop`'s notification for an event: the result (with the progress at that moment)
    /// for a start, `false` for a done or failed sync.
    fn notification(&self, ev: &Event) -> SyncNotification {
        match ev {
            Event::Start => SyncNotification::Syncing(SyncingResult { syncing: true, status: SyncProgressJson::from(&self.d.progress()) }),
            Event::Done { .. } | Event::Failed { .. } => SyncNotification::NotSyncing(false),
        }
    }

    /// Go `Syncing`: provides information when this node starts synchronising with the network
    /// and when it is finished.
    pub async fn syncing(&self, ctx: &CallContext) -> Result<quorum_rpc::Subscription, Error> {
        let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
        let rpc_sub = notifier.create_subscription().await;
        let (rx, sub) = self.d.events.subscribe();
        // the feed delivers on a blocking channel: a thread moves the notifications over; it ends
        // when the subscription is dropped (the feed drops the sender)
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel::<SyncNotification>();
        let api = self.clone();
        let _ = std::thread::Builder::new().name("syncing-subscription".into()).spawn(move || {
            while let Ok(ev) = rx.recv() {
                if tx.send(api.notification(&ev)).is_err() {
                    return;
                }
            }
        });
        let (id, state) = (rpc_sub.id.clone(), rpc_sub.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(n) = notifications.recv() => { let _ = notifier.notify(&id, &n).await; }
                    _ = state.err() => break,
                    _ = notifier.closed() => break,
                }
            }
            sub.unsubscribe();
        });
        Ok(rpc_sub)
    }

    /// The service, namespace `eth`.
    pub fn service(self) -> Service {
        Service::named("*downloader.PublicDownloaderAPI").subscription("syncing", move |c: CallContext| {
            let a = self.clone();
            async move { a.syncing(&c).await }
        })
    }
}
