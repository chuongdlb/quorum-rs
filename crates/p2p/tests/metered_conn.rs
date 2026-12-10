//! `p2p/metrics.go` `meteredConn`: traffic meters, connect meters and the active-peer gauge,
//! backed by `quorum-metrics`' default registry.

use quorum_metrics::{get_or_register_gauge, get_or_register_meter, set_enabled};
use quorum_p2p::conn::NetConn;
use quorum_p2p::metrics::new_metered_conn;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn pair() -> (NetConn, NetConn) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (a, b) = tokio::join!(TcpStream::connect(addr), l.accept());
    (NetConn::from_tcp(a.unwrap()).unwrap(), NetConn::from_tcp(b.unwrap().0).unwrap())
}

#[tokio::test]
async fn metered_conn_counts_traffic_and_peers() {
    // Disabled: the connection is returned untouched and nothing is registered.
    set_enabled(false);
    let (c, s) = pair().await;
    let (cl, cr) = (c.local, c.remote);
    let c = new_metered_conn(c, false);
    assert_eq!((c.local, c.remote), (cl, cr));
    assert!(quorum_metrics::get("p2p/dials").is_none(), "disabled metrics must not register anything");
    drop((c, s));

    set_enabled(true);
    let dials = get_or_register_meter("p2p/dials", None);
    let serves = get_or_register_meter("p2p/serves", None);
    let ingress = get_or_register_meter("p2p/ingress", None);
    let egress = get_or_register_meter("p2p/egress", None);
    let peers = get_or_register_gauge("p2p/peers", None);
    let (d0, s0, i0, e0, p0) = (dials.count(), serves.count(), ingress.count(), egress.count(), peers.value());

    let (c, s) = pair().await;
    let mut c = new_metered_conn(c, false);
    let mut s = new_metered_conn(s, true);
    assert_eq!(dials.count() - d0, 1);
    assert_eq!(serves.count() - s0, 1);
    assert_eq!(peers.value() - p0, 2);

    c.stream.write_all(b"hello world").await.unwrap();
    c.stream.flush().await.unwrap();
    let mut buf = [0u8; 11];
    s.stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello world");
    s.stream.write_all(b"pong").await.unwrap();
    let mut buf = [0u8; 4];
    c.stream.read_exact(&mut buf).await.unwrap();
    // Both ends are metered, so each byte is counted once on each side.
    assert_eq!(egress.count() - e0, 11 + 4);
    assert_eq!(ingress.count() - i0, 11 + 4);

    // A graceful close and a plain drop each release the gauge exactly once.
    c.stream.shutdown().await.unwrap();
    drop(c);
    assert_eq!(peers.value() - p0, 1);
    drop(s);
    assert_eq!(peers.value() - p0, 0);
}
