//! Hard deadline for the spawned Go oracle processes of the live-interop tests: a process that is
//! still registered after its deadline (default 60 s, `QUORUM_TEST_DEADLINE_SECS` overrides) makes
//! the watchdog kill every registered child by its recorded PID and end the test binary with a
//! clear message, so a hang on either side (Rust or Go) can never leave a test or a Go node
//! running. Normal and panicking exits unregister (and kill) the child through the `Drop` impl of
//! the owning guard.
#![allow(dead_code)]

use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

struct Entry {
    pid: u32,
    label: String,
    deadline: Instant,
}

static REG: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static START: Once = Once::new();

pub fn default_deadline() -> Duration {
    Duration::from_secs(std::env::var("QUORUM_TEST_DEADLINE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60))
}

/// Registers a spawned child process (by PID) with the default deadline.
pub fn register(pid: u32, label: &str) {
    register_for(pid, label, default_deadline())
}

pub fn register_for(pid: u32, label: &str, after: Duration) {
    REG.lock().unwrap().push(Entry { pid, label: label.to_string(), deadline: Instant::now() + after });
    START.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(250));
            let reg = REG.lock().unwrap();
            let now = Instant::now();
            if let Some(e) = reg.iter().find(|e| now >= e.deadline) {
                eprintln!("\nTEST DEADLINE EXCEEDED: Go process {} (pid {}) is still running after its hard deadline; killing all registered Go processes and aborting the test binary", e.label, e.pid);
                for e in reg.iter() {
                    // kill only the recorded PIDs
                    let _ = std::process::Command::new("kill").arg("-9").arg(e.pid.to_string()).status();
                }
                std::process::exit(124);
            }
        });
    });
}

pub fn unregister(pid: u32) {
    REG.lock().unwrap().retain(|e| e.pid != pid);
}
