//! Self test of the live-interop watchdog (`common/watchdog.rs`): a registered child that
//! outlives its deadline is killed by its recorded PID and the test binary exits with 124 and a
//! clear message instead of hanging.

#[path = "common/watchdog.rs"]
mod watchdog;

use std::process::{Command, Stdio};

#[test]
fn hung_child_is_killed_and_binary_exits_124() {
    if std::env::var("QRS_WATCHDOG_CHILD").is_ok() {
        // re-executed copy: register a sleeping child with a 1 s deadline and hang forever
        let c = Command::new("sleep").arg("300").stdout(Stdio::null()).spawn().unwrap();
        println!("CHILD_PID {}", c.id());
        watchdog::register_for(c.id(), "sleep", std::time::Duration::from_secs(1));
        std::thread::sleep(std::time::Duration::from_secs(120));
        panic!("watchdog did not fire");
    }
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(exe).args(["hung_child_is_killed_and_binary_exits_124", "--exact", "--nocapture", "--test-threads=1"]).env("QRS_WATCHDOG_CHILD", "1").output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(124), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stderr.contains("TEST DEADLINE EXCEEDED"), "{stderr}");
    let pid: u32 = stdout.split("CHILD_PID ").nth(1).expect("child pid").split_whitespace().next().unwrap().parse().unwrap();
    // the sleeping child is gone (kill -0 fails)
    std::thread::sleep(std::time::Duration::from_millis(300));
    let alive = Command::new("kill").arg("-0").arg(pid.to_string()).stderr(Stdio::null()).status().unwrap().success();
    assert!(!alive, "child {pid} still alive after the watchdog fired");
}
