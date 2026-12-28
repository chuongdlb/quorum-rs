//! Static peers that dial each other in the same instant ("crossing" dials: each side's own
//! outbound connection and the other side's inbound one are both set up, each side refuses the
//! other's as "already connected" at the add-peer checkpoint, and both drop) and the redial that
//! follows one dial history expiry later.
//!
//! The redial of such a pair, with the exact timers of the dial scheduler, is in the same instant
//! on both sides again and crosses again with the same probability as the first dial: 40 % of the
//! pairs that crossed cross again, in Go as in Rust without the jitter (300 pairs, 35 s cycles:
//! Go 64 crossed, 26 of them still apart after two cycles, 2 after 130 s; Rust without the
//! jitter 108 crossed, 36 apart after two cycles, 2 after 130 s), so a pair can stay apart for
//! many cycles (seen with five geth started together: a pair that stayed apart for 175 s). The
//! dial scheduler adds a random delay (`dial::DIAL_HISTORY_JITTER`, drawn per history entry) to
//! the expiry of an entry, so that the two redials differ by more than the setup of a
//! connection takes; the mutant test shows the pairs that stay apart without it.
//!
//! In process, 127.0.0.1 only. The first dial of both sides of a pair waits for the other at a
//! barrier, so that the pair dials in the same instant, as Go's own pair does in the measurement
//! (`oracle/meshgate/main.go`: the same gate on Go's `p2p.Server`). The dial history expiration is shortened
//! (`QUORUM_REDIAL_EXPIRATION_MS`, 3000) so that many cycles fit in a test: what decides whether
//! two redials cross is the difference of the two redial instants against the time a connection
//! takes to be set up, which does not depend on the length of the cycle.
//!
//! Whether a pair of simultaneous dials crosses is decided by which of the two connections
//! reaches the add-peer checkpoint first on each side, i.e. by the scheduling of the two
//! handshake tasks. Before the port to Linux the no-jitter mutant relied on that race still
//! producing three crossings in a row; on a loaded host the handshake race is noisier than the
//! ~0.1 ms setup time and h3 became a chance event. The first pair of the mutant test therefore
//! runs with test-only transport delays (`DelayedInboundTransport`: outbound checkpoint, then
//! inbound checkpoint, then a delayed rejection close) that make both outbounds win on both
//! sides and keep both rejections pending while the other is decided. The delays are large
//! (100/115 ms) so handshake scheduling cannot decide the crossing, but their difference (the
//! crossing window, ~15 ms) is far below the 1 s dial-history jitter: the probe's exact-timer
//! redials cross deterministically every cycle without jitter, while with the jitter the two
//! redials differ by up to 1 s and the probe reconnects like any other pair. The other pairs
//! and the jitter test use the plain transport and the same assertion as before.
//!
//! `QUORUM_REDIAL_PAIRS` (300), `QUORUM_REDIAL_CONC` (20 pairs at a time), `QUORUM_REDIAL_REAL=1`
//! (the 35 s of Go, 130 s limit).

mod common;

use quorum_common::duration::Duration as QDuration;
use quorum_crypto::generate_key;
use quorum_p2p::conn::NetConn;
use quorum_p2p::dial::{NodeDialer, TcpDialer};
use quorum_p2p::enode::Node;
use quorum_p2p::message::{Msg, MsgReader, MsgWriter};
use quorum_p2p::peer_error::Error as P2pError;
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::server::{Config, Server};
use quorum_p2p::transport::{new_rlpx, ProtoHandshake, RlpxTransport, Transport};
use quorum_p2p::util::{BoxFuture, Signal};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn proto() -> Vec<Protocol> {
    vec![Protocol::new(
        "eth",
        66,
        17,
        run_fn(|_p, rw| async move {
            loop {
                let m = rw.read_msg().await?;
                m.discard()?;
            }
        }),
    )]
}

/// The first dial of each side of a pair waits until the other side is about to dial.
struct Gate {
    arrived: AtomicUsize,
    notify: tokio::sync::Notify,
}

struct GatedDialer {
    gate: Arc<Gate>,
    /// the first dial of this side starts this long after the gate opened
    skew: Duration,
    first: std::sync::Once,
    inner: TcpDialer,
}

impl NodeDialer for GatedDialer {
    fn dial<'a>(&'a self, ctx: Signal, dest: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>> {
        Box::pin(async move {
            let mut first = false;
            self.first.call_once(|| first = true);
            if first {
                if self.gate.arrived.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                    self.gate.notify.notify_waiters();
                } else {
                    let w = self.gate.notify.notified();
                    tokio::pin!(w);
                    w.as_mut().enable();
                    if self.gate.arrived.load(Ordering::SeqCst) < 2 {
                        let _ = tokio::time::timeout(Duration::from_secs(2), w).await;
                    }
                }
            }
            if first && !self.skew.is_zero() {
                tokio::time::sleep(self.skew).await;
            }
            self.inner.dial(ctx, dest).await
        })
    }
}

/// Wraps the RLPx transport with the test-only delays used by the livelock probe: the inbound
/// side waits `enc_delay` after the encryption handshake and `proto_delay` after the protocol
/// handshake, the outbound side waits `proto_delay` after the protocol handshake, and a
/// rejected inbound connection waits `close_delay` before closing.
///
/// Crossing two simultaneous dials means each side adds its own outbound connection before
/// the other side's inbound one, and both inbound rejections are decided before either
/// rejection removes the other side's outbound peer. With the plain transport that race is
/// decided by handshake task scheduling; on a loaded host it is noisier than the ~0.1 ms setup
/// time, so the no-jitter mutant (three crossings in a row) becomes a rare chance event.
/// Delaying the outbound checkpoint a little, the inbound checkpoints more, and the close after
/// an inbound rejection makes the two outbounds win and both rejections decide first,
/// deterministically, without changing the dial scheduler or the assertion.
struct DelayedInboundTransport {
    inner: RlpxTransport,
    inbound: bool,
    enc_delay: Duration,
    proto_delay: Duration,
    close_delay: Duration,
}

impl MsgReader for DelayedInboundTransport {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        self.inner.read_msg()
    }
}

impl MsgWriter for DelayedInboundTransport {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        self.inner.write_msg(msg)
    }
}

impl Transport for DelayedInboundTransport {
    fn do_enc_handshake<'a>(&'a self, prv: &'a quorum_crypto::PrivateKey) -> BoxFuture<'a, Result<quorum_crypto::PublicKey, P2pError>> {
        Box::pin(async move {
            let r = self.inner.do_enc_handshake(prv).await;
            if self.inbound && !self.enc_delay.is_zero() {
                tokio::time::sleep(self.enc_delay).await;
            }
            r
        })
    }

    fn do_proto_handshake<'a>(&'a self, our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake, P2pError>> {
        Box::pin(async move {
            let r = self.inner.do_proto_handshake(our).await;
            if !self.proto_delay.is_zero() {
                tokio::time::sleep(self.proto_delay).await;
            }
            r
        })
    }

    fn close<'a>(&'a self, err: &'a P2pError) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // Hold a rejected inbound connection open briefly so that the other side's
            // simultaneous inbound rejection is decided while both outbound peers still
            // exist; otherwise one rejection can clear the peer slot before the other
            // side's check and the pair ends up connected through one of the two dials.
            if self.inbound && !self.close_delay.is_zero() {
                tokio::time::sleep(self.close_delay).await;
            }
            self.inner.close(err).await
        })
    }
}

fn node(key: &quorum_crypto::PrivateKey, port: u16) -> Node {
    quorum_p2p::enode::new_v4(&key.public_key(), Some("127.0.0.1".parse().unwrap()), port, 0)
}

#[derive(Clone)]
struct Params {
    /// the first dial of the second server of each pair starts this much later than the first's
    skew: Duration,
    expiration: Duration,
    limit: Duration,
    jitter: Option<QDuration>,
    /// test-only checkpoint delays (see DelayedInboundTransport)
    inbound_delay: Duration,
    outbound_delay: Duration,
    enc_delay: Duration,
    close_delay: Duration,
    /// delays for the first pair only (the deterministic livelock probe)
    probe_inbound_delay: Duration,
    probe_outbound_delay: Duration,
    probe_enc_delay: Duration,
    probe_close_delay: Duration,
    /// probe only: add the static peer after both servers started, so the two dial-history
    /// timestamps are taken together (see `run`)
    defer_static: bool,
}

/// The seconds from the start until both sides of the pair see a peer, `None` after the limit.
async fn pair(p: &Params, gated: bool) -> Option<f64> {
    let inbound_delay = p.inbound_delay;
    let outbound_delay = p.outbound_delay;
    let enc_delay = p.enc_delay;
    let close_delay = p.close_delay;
    let (ka, kb) = (generate_key(), generate_key());
    let (pa, pb) = (common::free_tcp_port(), common::free_tcp_port());
    let (na, nb) = (node(&ka, pa), node(&kb, pb));
    let (na_late, nb_late) = (na.clone(), nb.clone());
    let gate = Arc::new(Gate { arrived: AtomicUsize::new(0), notify: tokio::sync::Notify::new() });
    let mk = |key: quorum_crypto::PrivateKey, port: u16, other: Node, skew: Duration| {
        let dialer: Option<Arc<dyn NodeDialer>> = if gated { Some(Arc::new(GatedDialer { gate: gate.clone(), skew, first: std::sync::Once::new(), inner: TcpDialer { timeout: Duration::from_secs(15) } })) } else { None };
        Server::new(Config {
            private_key: Some(key),
            max_peers: 10,
            no_discovery: true,
            listen_addr: format!("127.0.0.1:{port}"),
            name: "mesh".into(),
            protocols: proto(),
            static_nodes: if p.defer_static { vec![] } else { vec![other] },
            dialer,
            new_transport: Some(Arc::new(move |fd, dial_dest| {
                let inbound = dial_dest.is_none();
                Box::pin(async move {
                    let (enc_delay, proto_delay) = if inbound { (enc_delay, inbound_delay) } else { (Duration::ZERO, outbound_delay) };
                    Arc::new(DelayedInboundTransport { inner: new_rlpx(fd, dial_dest), inbound, enc_delay, proto_delay, close_delay })
                        as Arc<dyn Transport>
                })
            })),
            dial_history_expiration: Some(QDuration(p.expiration.as_nanos() as i64)),
            dial_history_jitter: p.jitter,
            ..Default::default()
        })
    };
    let (sa, sb) = (mk(ka, pa, nb, Duration::ZERO), mk(kb, pb, na, p.skew));
    let start = Instant::now();
    let (a, b) = (tokio::spawn({ let s = sa.clone(); async move { s.start().await } }), tokio::spawn({ let s = sb.clone(); async move { s.start().await } }));
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    if p.defer_static {
        // Both servers are up and their dial schedulers are idle: adding the static peer to
        // both at once makes the two dial-history timestamps (and so the redials) coincide.
        tokio::join!(sa.add_peer(nb_late), sb.add_peer(na_late));
    }
    let mut ok = None;
    // A crossing leaves both sides briefly holding their own outbound connection until the
    // delayed inbound checkpoint rejects the other one and the peer is torn down; only a
    // peer that stays present for the whole window counts as connected.
    let settle = if p.inbound_delay.is_zero() && p.outbound_delay.is_zero() {
        Duration::from_millis(50)
    } else {
        p.inbound_delay + p.outbound_delay + Duration::from_secs(2)
    };
    while start.elapsed() < p.limit {
        if sa.peer_count().await >= 1 && sb.peer_count().await >= 1 {
            let connected = start.elapsed().as_secs_f64();
            let until = Instant::now() + settle;
            let mut stable = true;
            while Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if sa.peer_count().await < 1 || sb.peer_count().await < 1 {
                    stable = false;
                    break;
                }
            }
            if stable {
                ok = Some(connected);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sa.stop().await;
    sb.stop().await;
    ok
}

fn env_usize(k: &str, d: usize) -> usize {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

/// Runs the pairs `conc` at a time; returns the connect times in seconds (None: never).
async fn run(p: Params, pairs: usize, conc: usize, gated: bool) -> Vec<Option<f64>> {
    let p = Arc::new(p);
    let probe_set = !p.probe_inbound_delay.is_zero()
        || !p.probe_outbound_delay.is_zero()
        || !p.probe_enc_delay.is_zero()
        || !p.probe_close_delay.is_zero();
    let mut out = vec![];
    let remaining = if probe_set && pairs > 0 {
        // The probe pair runs alone first: with the other pairs starting at the same time,
        // scheduler load can delay one of its two dial schedulers by tens of ms and skew the
        // two dial-history timestamps by more than the crossing window.
        let mut pp = (*p).clone();
        pp.inbound_delay = p.probe_inbound_delay;
        pp.outbound_delay = p.probe_outbound_delay;
        pp.enc_delay = p.probe_enc_delay;
        pp.close_delay = p.probe_close_delay;
        pp.defer_static = true;
        out.push(pair(&pp, gated).await);
        pairs - 1
    } else {
        pairs
    };
    let sem = Arc::new(tokio::sync::Semaphore::new(conc));
    let mut hs = vec![];
    for _ in 0..remaining {
        let permit = sem.clone().acquire_owned().await.unwrap();
        let base = p.clone();
        hs.push(tokio::spawn(async move {
            let r = pair(&base, gated).await;
            drop(permit);
            r
        }));
    }
    for h in hs {
        out.push(h.await.unwrap());
    }
    out
}

/// Cycle histogram: connected within the first attempt (< half a cycle) / after k cycles / never.
fn report(what: &str, r: &[Option<f64>], cycle: f64) -> Vec<usize> {
    let mut hist = vec![0usize; 6];
    let mut never = 0;
    for t in r {
        match t {
            None => never += 1,
            Some(t) => {
                let k = ((t + cycle * 0.25) / cycle).floor() as usize;
                hist[k.min(5)] += 1;
            }
        }
    }
    println!("{what}: {} pairs; first attempt {}, after 1 cycle {}, after 2 {}, after 3 {}, after 4 {}, 5+ {}, never {never}", r.len(), hist[0], hist[1], hist[2], hist[3], hist[4], hist[5]);
    let mut v = hist;
    v.push(never);
    v
}

fn params(jitter: Option<QDuration>) -> (Params, f64) {
    let real = std::env::var("QUORUM_REDIAL_REAL").is_ok();
    let exp = if real { Duration::from_secs(35) } else { Duration::from_millis(env_usize("QUORUM_REDIAL_EXPIRATION_MS", 3000) as u64) };
    let limit = if real { Duration::from_secs(130) } else { exp * 8 };
    (
        Params {
            skew: Duration::ZERO,
            expiration: exp,
            limit,
            jitter,
            inbound_delay: Duration::ZERO,
            outbound_delay: Duration::ZERO,
            enc_delay: Duration::ZERO,
            close_delay: Duration::ZERO,
            probe_inbound_delay: Duration::ZERO,
            probe_outbound_delay: Duration::ZERO,
            probe_enc_delay: Duration::ZERO,
            probe_close_delay: Duration::ZERO,
            defer_static: false,
        },
        exp.as_secs_f64(),
    )
}

/// With the jitter of the dial scheduler (the default), the pairs that crossed are together again
/// within two cycles, all of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crossed_static_pairs_reconnect_within_two_cycles() {
    let (p, cycle) = params(None);
    let r = run(p, env_usize("QUORUM_REDIAL_PAIRS", 300), env_usize("QUORUM_REDIAL_CONC", 20), true).await;
    let h = report("with jitter (default)", &r, cycle);
    let crossed: usize = h[1..].iter().sum();
    assert!(crossed >= 10, "only {crossed} pairs crossed: the gate does not make the pairs dial together");
    assert_eq!(h[3] + h[4] + h[5] + h[6], 0, "pairs not together within two cycles: {h:?}");
}

/// The mutant: without the jitter (Go's exact interval) pairs that crossed once keep crossing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crossed_static_pairs_livelock_without_jitter() {
    let (p, cycle) = params(Some(QDuration(0)));
    // The first pair gets the deterministic crossing window described at
    // DelayedInboundTransport, so its simultaneous redials cross every cycle regardless of
    // host handshake scheduling; the other pairs run unmodified.
    // The crossing window is inbound_delay + enc_delay - outbound_delay. It is kept far
    // below the dial-history jitter (DIAL_HISTORY_JITTER = 1 s): without jitter the two
    // redials of the probe are simultaneous (difference ~0), so they cross every cycle; with
    // the jitter the redials differ by up to 1 s and almost never fall inside this window.
    // The absolute delays are large enough to dominate handshake task scheduling on a loaded
    // host, while their difference (the window) stays ~15 ms.
    let p = Params {
        probe_enc_delay: Duration::ZERO,
        probe_outbound_delay: Duration::from_millis(100),
        probe_inbound_delay: Duration::from_millis(115),
        probe_close_delay: Duration::from_millis(300),
        ..p
    };
    let r = run(p, env_usize("QUORUM_REDIAL_PAIRS", 300), env_usize("QUORUM_REDIAL_CONC", 20), true).await;
    let h = report("without jitter (mutant)", &r, cycle);
    assert!(h[3] + h[4] + h[5] + h[6] > 0, "no pair was still apart after 2 cycles without the jitter: {h:?}");
}

/// The share of pairs that crossed on their first dial, by the difference of the two dial
/// instants. Both ends of the crossing are decided by which of the two connections of the pair
/// each side adds first (own outbound first on both sides when the dials are simultaneous, since
/// the recipient of an RLPx handshake finishes its encryption handshake first but receives the
/// other side's hello later), so the share falls from "most" to nothing as the skew grows to a
/// few round trips. The same sweep with Go's `p2p.Server` is `oracle/meshgate/main.go` (the Go column in
/// the commit message / ledger); this one prints Rust's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_dial_crossing_share_by_dial_skew() {
    let pairs = env_usize("QUORUM_REDIAL_PAIRS", 200);
    let mut shares = vec![];
    for skew_us in [0u64, 100, 300, 1000, 3000] {
        let (mut p, _) = params(None);
        p.skew = Duration::from_micros(skew_us);
        p.limit = Duration::from_millis(1000);
        // no redial inside the window: the history expiration is longer than the limit
        p.expiration = Duration::from_secs(35);
        let r = run(p, pairs, 10, true).await;
        let crossed = r.iter().filter(|t| t.is_none()).count();
        println!("skew {skew_us:>5} us: {crossed} of {pairs} pairs crossed on the first dial");
        shares.push(crossed as f64 / pairs as f64);
    }
    assert!(shares[4] < 0.1, "pairs that dial 3 ms apart cross: {shares:?}");
    assert!(shares[0] > shares[4], "no skew dependence: {shares:?}");
}
