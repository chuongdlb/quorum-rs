//! `--vmodule` through the real `geth` entry point (`bin/geth/src/run.rs`): both the glog handler
//! and the `log` facade max level must honour the per-file level. The test runs `dumpconfig` on a
//! config file with an unsupported key, which logs a `warn` from `bin/geth/src/config.rs` through
//! the `log` facade. With `--verbosity 1` (Error) that warn must be dropped; with
//! `--vmodule=config.rs=3` it must be printed, exactly as Go's glog does.

use std::process::Command;

fn geth(dir: &std::path::Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_geth"))
        .env("PRIVATE_CONFIG", "ignore")
        .arg("--datadir")
        .arg(dir.join("data"))
        .arg("--config")
        .arg(dir.join("c.toml"))
        .arg("--verbosity")
        .arg("1")
        .args(extra)
        .arg("dumpconfig")
        .output()
        .expect("run geth")
}

#[test]
fn run_vmodule_raises_a_high_level_log_from_a_matching_file() {
    let dir = std::env::temp_dir().join(format!("geth-vmodule-wiring-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("c.toml"), "[Eth]\nNetworkId = 5\nBogus = 1\n").unwrap();

    let plain = geth(&dir, &[]);
    assert!(plain.status.success(), "{}", String::from_utf8_lossy(&plain.stderr));
    let err = String::from_utf8_lossy(&plain.stderr);
    assert!(!err.contains("Ignoring unsupported key Eth.Bogus"), "verbosity 1 must drop the config.rs warn:\n{err}");

    let wired = geth(&dir, &["--vmodule", "config.rs=3"]);
    assert!(wired.status.success(), "{}", String::from_utf8_lossy(&wired.stderr));
    let err = String::from_utf8_lossy(&wired.stderr);
    assert!(
        err.contains("Ignoring unsupported key Eth.Bogus"),
        "run.rs did not wire --vmodule to the glog handler and the log facade:\n{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
