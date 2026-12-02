//! Go's `Server.Stop` closes the listeners: after it returns the TCP port refuses connections
//! and can be bound again in the same process (an in-process restart on the same port works),
//! and so can the discovery UDP port.

use quorum_crypto::generate_key;
use quorum_p2p::server::{Config, Server};
use std::sync::Arc;

fn config(listen: &str, discovery: bool) -> Config {
    Config { private_key: Some(generate_key()), max_peers: 5, no_discovery: !discovery, listen_addr: listen.into(), name: "stop-test".into(), ..Default::default() }
}

fn port_of(srv: &Arc<Server>) -> u16 {
    srv.listen_addr().rsplit(':').next().unwrap().parse().unwrap()
}

async fn check_closed(discovery: bool) {
    let srv = Server::new(config("127.0.0.1:0", discovery));
    srv.start().await.expect("start");
    let port = port_of(&srv);
    // while running the port accepts
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("the running server accepts connections");

    srv.stop().await;

    // a dial to a stopped server is refused
    let e = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect_err("a stopped server must not accept");
    assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused, "{e}");
    // the TCP port can be bound again in this process, and a new server can listen on it
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("the TCP port is free after stop");
    drop(l);
    if discovery {
        let u = tokio::net::UdpSocket::bind(("127.0.0.1", port)).await.expect("the discovery UDP port is free after stop");
        drop(u);
    }
    // restart on the same port
    let again = Server::new(config(&format!("127.0.0.1:{port}"), discovery));
    again.start().await.expect("restart on the same port");
    assert_eq!(port_of(&again), port);
    again.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_closes_the_tcp_listener() {
    check_closed(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_closes_the_discovery_socket() {
    check_closed(true).await;
}
