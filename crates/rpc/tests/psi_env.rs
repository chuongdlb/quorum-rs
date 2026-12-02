//! Port of Go `TestClient_whenProvidingPSIViaEnvVar`. It lives in its own test binary because
//! it sets the process environment.

mod common;

use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_when_providing_psi_via_env_var() {
    for transport in ["http", "ws"] {
        std::env::set_var("QUORUM_PSI", "PS1");
        let server = new_test_server();
        let handler = if transport == "ws" { server.websocket_handler(&["*".to_string()]) } else { rpc_http_handler(&server) };
        let hs = http_test_server(handler).await;
        let endpoint = format!("{}://{}", transport, hs.addr());
        let client = quorum_rpc::dial(&endpoint).await.unwrap();
        let resp: EchoPsiResult = client.call("test_echoCtxPSI", ()).await.unwrap();
        assert_eq!(resp.psi, "PS1", "{endpoint}");
        std::env::remove_var("QUORUM_PSI");
        server.stop();
    }
}
