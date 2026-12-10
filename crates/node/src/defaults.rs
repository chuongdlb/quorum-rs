//! Port of `node/defaults.go`.

use crate::config::Config;
use quorum_rpc::http::DEFAULT_HTTP_TIMEOUTS;
use std::path::PathBuf;

pub const DEFAULT_HTTP_HOST: &str = "localhost";
pub const DEFAULT_HTTP_PORT: i64 = 8545;
pub const DEFAULT_WS_HOST: &str = "localhost";
pub const DEFAULT_WS_PORT: i64 = 8546;
pub const DEFAULT_GRAPHQL_HOST: &str = "localhost";
pub const DEFAULT_GRAPHQL_PORT: i64 = 8547;

/// Go `DefaultConfig`.
pub fn default_config() -> Config {
    let mut c = Config::default();
    c.data_dir = default_data_dir();
    c.http_port = DEFAULT_HTTP_PORT;
    c.http_modules = vec!["net".into(), "web3".into()];
    c.http_virtual_hosts = vec!["localhost".into()];
    c.http_timeouts = DEFAULT_HTTP_TIMEOUTS;
    c.ws_port = DEFAULT_WS_PORT;
    c.ws_modules = vec!["net".into(), "web3".into()];
    c.graphql_virtual_hosts = vec!["localhost".into()];
    c.p2p.listen_addr = ":30303".into();
    c.p2p.max_peers = 50;
    c.p2p.nat = Some(quorum_p2p::nat::any());
    c
}

/// Go `DefaultDataDir`: the default data directory to use for the databases and other
/// persistence requirements.
pub fn default_data_dir() -> String {
    let home = home_dir();
    if !home.is_empty() {
        let p: PathBuf = if cfg!(target_os = "macos") { PathBuf::from(&home).join("Library").join("Ethereum") } else { PathBuf::from(&home).join(".ethereum") };
        return p.to_string_lossy().into_owned();
    }
    // As we cannot guess a stable location, return empty and handle later
    String::new()
}

fn home_dir() -> String {
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return h;
        }
    }
    // Go falls back to os/user.Current().HomeDir
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_dir.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned();
        }
    }
    String::new()
}
