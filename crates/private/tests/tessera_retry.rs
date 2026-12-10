//! The retry loop of `receive` (5 attempts one second apart, then `os.Exit(112)`). This test
//! owns its process because it replaces the process-wide exit hook and retry delay.

use quorum_common::bytes_to_encrypted_payload_hash;
use quorum_private::tessera::{self, EXIT_HOOK, RETRY_DELAY};
use quorum_private::testutil::{MockServer, ServerResponse};
use quorum_private::PrivateTransactionManager;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

static EXIT_CODE: AtomicI32 = AtomicI32::new(-1);
static COUNT: Mutex<usize> = Mutex::new(0);

fn record_exit(code: i32) {
    EXIT_CODE.store(code, Ordering::SeqCst);
}

#[test]
fn receive_retries_five_times_then_exits_112() {
    *RETRY_DELAY.write().unwrap() = Duration::from_millis(5);
    *EXIT_HOOK.write().unwrap() = record_exit;
    let server = MockServer::start_tcp(|_| {
        *COUNT.lock().unwrap() += 1;
        ServerResponse::status(503)
    });
    let t = tessera::new(server.client(), b"2.0.0");
    let err = t.receive(&bytes_to_encrypted_payload_hash(b"abc")).unwrap_err();
    assert_eq!(err.0, "503 status: ");
    assert_eq!(*COUNT.lock().unwrap(), 5, "five attempts");
    assert_eq!(EXIT_CODE.load(Ordering::SeqCst), 112, "os.Exit(112)");

    // a transient failure recovers without exiting
    EXIT_CODE.store(-1, Ordering::SeqCst);
    *COUNT.lock().unwrap() = 0;
    let server = MockServer::start_tcp(|_| {
        let mut c = COUNT.lock().unwrap();
        *c += 1;
        if *c < 3 {
            ServerResponse::status(500)
        } else {
            ServerResponse::ok(r#"{"payload":"cGF5","privacyFlag":0}"#)
        }
    });
    let t = tessera::new(server.client(), b"2.0.0");
    let (_, _, data, _) = t.receive(&bytes_to_encrypted_payload_hash(b"abc")).unwrap();
    assert_eq!(data.unwrap(), b"pay");
    assert_eq!(*COUNT.lock().unwrap(), 3);
    assert_eq!(EXIT_CODE.load(Ordering::SeqCst), -1);
}
