//! A TCP relay between a syncing node and its source that stops forwarding after a byte budget,
//! to interrupt a sync in the middle: the relay is the only path to the source, so once it
//! stalls the syncer makes no more progress and the test stops it (cleanly) with a partially
//! downloaded state on disk. The RLPx handshake and the traffic pass through unchanged (the
//! relay never reads the encrypted stream).
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub struct StallProxy {
    pub port: u16,
    /// Bytes forwarded from the source to the syncer.
    pub forwarded: Arc<AtomicU64>,
    pub stalled: Arc<AtomicBool>,
}

impl StallProxy {
    /// Relays `127.0.0.1:<port>` to `target_port`; after `budget` bytes from the source it
    /// stops forwarding in both directions (and keeps the connections open).
    pub async fn start(target_port: u16, budget: u64) -> StallProxy {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let forwarded = Arc::new(AtomicU64::new(0));
        let stalled = Arc::new(AtomicBool::new(false));
        let (f, s) = (forwarded.clone(), stalled.clone());
        tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else { return };
                let Ok(server) = TcpStream::connect(("127.0.0.1", target_port)).await else { continue };
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                let (s1, s2) = (s.clone(), s.clone());
                let f = f.clone();
                // syncer -> source
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    while let Ok(n) = cr.read(&mut buf).await {
                        if n == 0 || s1.load(Ordering::SeqCst) {
                            break;
                        }
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    // stalled or closed: hold the connection
                    std::future::pending::<()>().await;
                });
                // source -> syncer
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    while let Ok(n) = sr.read(&mut buf).await {
                        if n == 0 || s2.load(Ordering::SeqCst) {
                            break;
                        }
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        if f.fetch_add(n as u64, Ordering::SeqCst) + n as u64 >= budget {
                            s2.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    std::future::pending::<()>().await;
                });
            }
        });
        StallProxy { port, forwarded, stalled }
    }

    /// Waits until the budget is used up; false if `limit` passes first.
    pub async fn wait_stalled(&self, limit: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while !self.stalled.load(Ordering::SeqCst) {
            if start.elapsed() >= limit {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        true
    }
}
