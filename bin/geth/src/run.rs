//! The `geth` entry point (Go `cmd/geth/main.go`).

use crate::cmds;
use crate::config::{load_config, set_eth_config, set_node_config, default_node_config, EthConfig, GethConfig};
use crate::ethereum::Ethereum;
use crate::flags::{Cli, Command, Flags};
use quorum_node::Node;
use std::sync::Arc;

pub fn fatal(msg: impl std::fmt::Display) -> ! {
    eprintln!("Fatal: {msg}");
    std::process::exit(1)
}

/// Go's logging setup: a glog handler on stderr at the verbosity (default 3).
pub fn setup_logging(f: &Flags) {
    use quorum_log::{GlogHandler, Lvl};
    let output = quorum_log::stream_handler(std::io::stderr(), quorum_log::terminal_format(false));
    let glogger = GlogHandler::new(output);
    glogger.verbosity_raw(f.verbosity.unwrap_or(3));
    if let Some(v) = &f.vmodule {
        let _ = glogger.vmodule(v);
    }
    quorum_log::root().set_handler(glogger);
    quorum_log::init_facade_bridge();
    let _ = Lvl::Info;
}

/// Go `quorumInitialisePrivacy`.
pub fn initialise_privacy(f: &Flags) -> Result<(), String> {
    let mut cfg = quorum_private::get_legacy_environment_config()?;
    if let Some(v) = &f.ptm_socket {
        cfg.set_socket(v);
    }
    if let Some(v) = &f.ptm_url {
        cfg.set_http_url(v);
    }
    if let Some(v) = f.ptm_timeout {
        cfg.set_timeout(v);
    }
    if let Some(v) = f.ptm_dialtimeout {
        cfg.set_dial_timeout(v);
    }
    if let Some(v) = f.ptm_http_idletimeout {
        cfg.set_http_idle_conn_timeout(v);
    }
    if let Some(v) = f.ptm_http_writebuffersize {
        cfg.set_http_write_buffer_size(v);
    }
    if let Some(v) = f.ptm_http_readbuffersize {
        cfg.set_http_read_buffer_size(v);
    }
    if let Some(v) = &f.ptm_tls_mode {
        cfg.set_tls_mode(v);
    }
    if let Some(v) = &f.ptm_tls_rootca {
        cfg.set_tls_root_ca(v);
    }
    if let Some(v) = &f.ptm_tls_clientcert {
        cfg.set_tls_client_cert(v);
    }
    if let Some(v) = &f.ptm_tls_clientkey {
        cfg.set_tls_client_key(v);
    }
    if let Some(v) = f.ptm_tls_insecureskipverify {
        cfg.set_tls_insecure_skip_verify(v);
    }
    cfg.validate()?;
    quorum_private::initialise_connection(&cfg, false)?;
    quorum_private::install_vm_fetcher();
    Ok(())
}

/// Go `makeConfigNode`: the configuration (defaults, file, flags) and a blank node.
pub fn make_config_node(f: &Flags) -> Result<(Arc<Node>, GethConfig), String> {
    initialise_privacy(f).map_err(|e| format!("Error initialising Private Transaction Manager: {e}"))?;
    let mut cfg = GethConfig { eth: EthConfig::default(), node: default_node_config() };
    if let Some(file) = &f.config {
        load_config(file, &mut cfg)?;
    }
    set_node_config(f, &mut cfg.node)?;
    let node = Node::new(&cfg.node).map_err(|e| format!("Failed to create the protocol stack: {e}"))?;
    set_eth_config(f, &mut cfg.eth)?;
    // Quorum (Go `SetEthConfig`)
    if quorum_private::is_quorum_privacy_enabled() && cfg.eth.sync_mode != "full" {
        return Err("Only the 'full' syncmode is supported when quorum privacy is enabled.".into());
    }
    quorum_params::set_quorum_immutability_threshold(cfg.eth.immutability_threshold);
    Ok((node, cfg))
}

pub fn run(cli: Cli) -> i32 {
    setup_logging(&cli.flags);
    // Go `app.Before`: debug.Setup (pprof server, profiles)
    if let Err(e) = crate::monitoring::setup_debug(&cli.flags) {
        eprintln!("{e}");
        return 1;
    }
    match &cli.command {
        Some(Command::Init { genesis }) => cmds::init_genesis(&cli.flags, genesis),
        Some(Command::Account { cmd }) => cmds::account(&cli.flags, cmd),
        Some(Command::Import { files }) => cmds::import_chain(&cli.flags, files),
        Some(Command::Export { file, first, last }) => cmds::export_chain(&cli.flags, file, *first, *last),
        Some(Command::Version) => cmds::version(),
        Some(Command::Dumpconfig) => cmds::dumpconfig(&cli.flags),
        Some(Command::Removedb) => cmds::removedb(&cli.flags),
        None => cmds::geth(&cli.flags),
    }
}
