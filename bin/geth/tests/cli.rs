use quorum_geth::config::{dump_config, load_config, parse_duration, set_eth_config, set_node_config, set_qlight_config, default_node_config, EthConfig, GethConfig};
use quorum_geth::flags::{normalize_args, Cli};
use clap::Parser;

fn parse(args: &[&str]) -> Cli {
    let mut v = vec!["geth".to_string()];
    v.extend(args.iter().map(|s| s.to_string()));
    Cli::parse_from(normalize_args(v))
}

#[test]
fn durations_like_go() {
    assert_eq!(parse_duration("3s").unwrap().as_secs(), 3);
    assert_eq!(parse_duration("1h30m").unwrap().as_secs(), 5400);
    assert_eq!(parse_duration("250ms").unwrap().as_millis(), 250);
    assert!(parse_duration("12").is_err());
    assert!(parse_duration("").is_err());
}

#[test]
fn the_flags_the_acceptance_harness_passes() {
    let cli = parse(&[
        "--datadir", "/d", "--config", "/c.toml", "--nodiscover", "--nat", "none", "--ipcdisable", "--networkid", "2026", "--syncmode", "full", "--http", "--http.addr",
        "127.0.0.1", "--http.port", "8545", "--http.api", "admin,eth", "--allow-insecure-unlock", "--verbosity", "3", "--snapshot=false", "--gcmode", "archive", "--immutabilitythreshold", "100",
        "--ptm.url", "http://x", "--ptm.timeout", "5", "--mine", "--miner.threads", "1", "--miner.etherbase", "0x0000000000000000000000000000000000000001",
        "--unlock", "0x01", "--password", "/pw", "--raft", "--raftport", "50401", "--raftblocktime", "50",
    ]);
    let f = &cli.flags;
    let mut n = default_node_config();
    set_node_config(f, &mut n).unwrap();
    assert_eq!(n.data_dir, "/d");
    assert!(n.p2p.no_discovery);
    assert_eq!(n.ipc_path, "");
    assert_eq!(n.http_host, "127.0.0.1");
    assert_eq!(n.http_port, 8545);
    assert_eq!(n.http_modules, vec!["admin", "eth"]);
    assert!(n.insecure_unlock_allowed);
    let mut e = EthConfig::default();
    set_eth_config(f, &mut e).unwrap();
    assert_eq!(e.network_id, 2026);
    assert!(e.no_pruning);
    assert_eq!(e.snapshot_cache, 0, "--snapshot=false folds the snapshot cache into the trie cache");
    assert_eq!(e.trie_clean_cache, 154 + 102);
    assert!(e.mine && e.raft_mode);
    assert_eq!(e.raft_port, 50401);
    assert_eq!(e.immutability_threshold, 100);
}

#[test]
fn single_dash_flags_and_bool_forms() {
    let cli = parse(&["-datadir", "/x", "-snapshot=false", "--http=true", "--nodiscover"]);
    assert_eq!(cli.flags.datadir.as_deref(), Some("/x"));
    assert_eq!(cli.flags.snapshot, Some(false));
    assert_eq!(cli.flags.http, Some(true));
    assert_eq!(cli.flags.nodiscover, Some(true));
    assert_eq!(parse(&[]).flags.http, None);
}

#[test]
fn cache_flags_split_like_go() {
    let cli = parse(&["--cache", "2000"]);
    let mut e = EthConfig::default();
    set_eth_config(&cli.flags, &mut e).unwrap();
    assert_eq!(e.database_cache, 2000 * 50 / 100);
    assert_eq!(e.trie_clean_cache, 2000 * 15 / 100);
    assert_eq!(e.trie_dirty_cache, 2000 * 25 / 100);
    assert_eq!(e.snapshot_cache, 2000 * 10 / 100);
    // not set: Go's ethconfig.Defaults
    let mut d = EthConfig::default();
    set_eth_config(&parse(&[]).flags, &mut d).unwrap();
    assert_eq!((d.database_cache, d.trie_clean_cache, d.trie_dirty_cache, d.snapshot_cache), (768, 154, 256, 102));
}

#[test]
fn toml_of_the_harness_and_dumpconfig_roundtrip() {
    let dir = std::env::temp_dir().join(format!("geth-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("c.toml");
    std::fs::write(&f, "[Node.P2P]\nListenAddr = \"127.0.0.1:4000\"\nNoDiscovery = true\nDiscoveryV5 = false\n\n[Eth]\nNetworkId = 77\n\n[Eth.TxPool]\nPriceLimit = 5\n\n[Node]\nhttpport = 9000\n").unwrap();
    let mut cfg = GethConfig::new();
    load_config(f.to_str().unwrap(), &mut cfg).unwrap();
    assert_eq!(cfg.node.p2p.listen_addr, "127.0.0.1:4000");
    assert!(cfg.node.p2p.no_discovery);
    assert_eq!(cfg.eth.network_id, 77);
    assert_eq!(cfg.eth.tx_pool.price_limit, 5);
    assert_eq!(cfg.node.http_port, 9000, "keys are case insensitive");
    // what dumpconfig prints loads back to the same values
    let dumped = dump_config(&cfg);
    let f2 = dir.join("d.toml");
    std::fs::write(&f2, dumped).unwrap();
    let mut back = GethConfig::new();
    load_config(f2.to_str().unwrap(), &mut back).unwrap();
    assert_eq!(back.eth.network_id, 77);
    assert_eq!(back.node.p2p.listen_addr, "127.0.0.1:4000");
    assert_eq!(back.eth.tx_pool.price_limit, 5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// KNOWN-ISSUES.md #2: `dumpconfig` must keep the hostname of a static DNS peer (no raft
/// port), and reading the dump back keeps it. It used to be written as an incomplete URL
/// (`enode://<id>`) because the node had no stored IP.
#[test]
fn dumpconfig_keeps_static_dns_hostname() {
    let dir = std::env::temp_dir().join(format!("geth-static-dns-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pk = "ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef";
    let url = format!("enode://{pk}@validator-0.invalid.svc.cluster.local:30303?discport=0");
    let f = dir.join("c.toml");
    std::fs::write(&f, format!("[Node.P2P]\nStaticNodes = [\"{url}\" ]\n")).unwrap();
    let mut cfg = GethConfig::new();
    load_config(f.to_str().unwrap(), &mut cfg).unwrap();
    assert_eq!(cfg.node.p2p.static_nodes.len(), 1);
    assert_eq!(cfg.node.p2p.static_nodes[0].host(), "validator-0.invalid.svc.cluster.local");
    let dumped = dump_config(&cfg);
    assert!(dumped.contains("validator-0.invalid.svc.cluster.local"), "dumpconfig dropped the static hostname: {dumped}");
    let f2 = dir.join("d.toml");
    std::fs::write(&f2, &dumped).unwrap();
    let mut back = GethConfig::new();
    load_config(f2.to_str().unwrap(), &mut back).unwrap();
    assert_eq!(back.node.p2p.static_nodes.len(), 1);
    assert_eq!(back.node.p2p.static_nodes[0].to_string(), url, "the dumped static node URL must round-trip");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keys of the TOML file that this node does not read are ignored but logged (Go would reject
/// them), and the miner keys it does read are applied.
#[test]
fn unknown_toml_keys_are_warned_about() {
    let dir = std::env::temp_dir().join(format!("geth-toml-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("c.toml");
    std::fs::write(&file, "[Eth]\nNetworkId = 5\nBogus = 1\n[Eth.Miner]\nGasFloor = 5\nWeird = true\n[Node.P2P]\nNope = 1\n").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_geth")).arg("--datadir").arg(dir.join("d")).arg("--config").arg(&file).arg("dumpconfig").output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{stderr}");
    for k in ["Eth.Bogus", "Eth.Miner.Weird", "Node.P2P.Nope"] {
        assert!(stderr.contains(&format!("Ignoring unsupported key {k} ")), "{k}: {stderr}");
    }
    assert!(!stderr.contains("Ignoring unsupported key Eth.NetworkId"), "{stderr}");
    assert!(stdout.contains("NetworkId = 5") && stdout.contains("GasFloor = 5"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Go `makeConfigNode` for the qlight server settings: defaults, then the file (`loadConfig`), then
/// `SetNodeConfig` and `SetQLightConfig` with the flags. `file` is the text of the TOML file, if any.
fn qlight_cfg(tag: &str, file: Option<&str>, args: &[&str]) -> GethConfig {
    let cli = parse(args);
    let mut cfg = GethConfig::new();
    if let Some(text) = file {
        let dir = std::env::temp_dir().join(format!("geth-qp2p-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("c.toml");
        std::fs::write(&f, text).unwrap();
        let r = load_config(f.to_str().unwrap(), &mut cfg);
        let _ = std::fs::remove_dir_all(&dir);
        r.unwrap();
    }
    set_node_config(&cli.flags, &mut cfg.node).unwrap();
    set_qlight_config(&cli.flags, &mut cfg.node, &mut cfg.eth).unwrap();
    cfg
}

const QP2P_FILE: &str = "[Node.QP2P]\nListenAddr = \"127.0.0.1:42506\"\n";

/// F-6: `[Node.QP2P]` of the config file is the qlight server's p2p config (Go `node.Config.QP2P`).
#[test]
fn qp2p_listen_addr_of_the_file_is_used() {
    let cfg = qlight_cfg("file", Some(QP2P_FILE), &["--qlight.server"]);
    assert_eq!(cfg.node.qp2p.as_ref().expect("qlight server has a QP2P").listen_addr, "127.0.0.1:42506");
    // the main p2p server is not touched by it
    assert_eq!(cfg.node.p2p.listen_addr, ":30303");
}

/// A flag given on the command line wins over the file (Go `SetQP2PConfig`: `ListenAddr` from
/// `--qlight.server.p2p.port`, `MaxPeers` 10 unless `--qlight.server.p2p.maxpeers`, permissioning only by flag).
#[test]
fn qp2p_flags_win_over_the_file() {
    let file = format!("{QP2P_FILE}MaxPeers = 3\nEnableNodePermission = true\nNodeDatabase = \"nodes.db\"\nDataDir = \"/qd\"\n");
    let cfg = qlight_cfg("flags", Some(&file), &["--qlight.server", "--qlight.server.p2p.port", "42507"]);
    let q = cfg.node.qp2p.as_ref().unwrap();
    assert_eq!(q.listen_addr, ":42507", "the port flag overrides the file's ListenAddr");
    assert_eq!(q.max_peers, 10, "SetQP2PConfig resets MaxPeers");
    assert!(!q.enable_node_permission, "SetQP2PConfig sets EnableNodePermission from the flag only");
    assert_eq!((q.node_database.as_str(), q.data_dir.as_str()), ("nodes.db", "/qd"), "keys that no flag sets keep the file's value");
    assert!(q.no_dial && q.no_discovery && !q.discovery_v5 && q.max_pending_peers == 0);
    // without the port flag the file's address stays; the other flags still apply over the file
    let cfg = qlight_cfg("flags2", Some(&file), &["--qlight.server", "--qlight.server.p2p.maxpeers", "4", "--qlight.server.p2p.permissioning"]);
    let q = cfg.node.qp2p.as_ref().unwrap();
    assert_eq!(q.listen_addr, "127.0.0.1:42506");
    assert_eq!(q.max_peers, 4);
    assert!(q.enable_node_permission);
}

/// Neither file nor flag: the qlight server keeps Go's default `:30305`; without `--qlight.server` there is no QP2P at all,
/// also when the file has the section (Go `SetQLightConfig`).
#[test]
fn qp2p_default_is_unchanged() {
    let cfg = qlight_cfg("default", None, &["--qlight.server"]);
    let q = cfg.node.qp2p.as_ref().unwrap();
    assert_eq!((q.listen_addr.as_str(), q.max_peers), (":30305", 10));
    assert!(qlight_cfg("noserver", None, &[]).node.qp2p.is_none());
    assert!(qlight_cfg("noserver2", Some(QP2P_FILE), &[]).node.qp2p.is_none());
    let q = qlight_cfg("portonly", None, &["--qlight.server", "--qlight.server.p2p.port", "42508"]).node.qp2p.unwrap();
    assert_eq!(q.listen_addr, ":42508");
}

/// `NAT` has no decoder in Go, in `[Node.QP2P]` as in `[Node.P2P]`: an error naming the key, not an ignored key.
#[test]
fn qp2p_nat_is_refused_like_in_p2p() {
    let dir = std::env::temp_dir().join(format!("geth-qp2p-nat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("c.toml");
    std::fs::write(&f, "[Node.QP2P]\nListenAddr = \"127.0.0.1:1\"\nNAT = \"none\"\n").unwrap();
    let err = load_config(f.to_str().unwrap(), &mut GethConfig::new()).unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(err.contains("line 3") && err.contains("p2p.Config.NAT"), "{err}");
}

/// dumpconfig of a qlight server writes `[Node.QP2P]`; reading that dump back with `--config` keeps the values (binary level).
#[test]
fn qp2p_dumpconfig_roundtrip() {
    let dir = std::env::temp_dir().join(format!("geth-qp2p-rt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dump = |file: &std::path::Path| {
        // an own datadir: the default one may be locked by a node of the user
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_geth")).env("PRIVATE_CONFIG", "ignore").arg("--datadir").arg(dir.join("data")).arg("--config").arg(file).arg("--qlight.server").arg("dumpconfig").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let f = dir.join("c.toml");
    std::fs::write(&f, format!("{QP2P_FILE}NodeDatabase = \"nodes.db\"\n")).unwrap();
    let first = dump(&f);
    let section = first.split("[Node.QP2P]").nth(1).unwrap_or_else(|| panic!("no [Node.QP2P] in the dump:\n{first}"));
    assert!(section.contains("ListenAddr = \"127.0.0.1:42506\"") && section.contains("NodeDatabase = \"nodes.db\""), "{section}");
    let f2 = dir.join("d.toml");
    std::fs::write(&f2, &first).unwrap();
    assert_eq!(dump(&f2), first, "the dump read back gives the same dump");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A node that is asked for a feature it does not have must not start (audit 3, H-2). Raft is
/// ported and no longer in the list.
#[test]
fn flags_of_missing_features_are_refused() {
    use quorum_geth::cmds::refuse_unported_flags;
    let cfg_of = |args: &[&str]| {
        let cli = parse(args);
        let mut cfg = GethConfig::new();
        set_node_config(&cli.flags, &mut cfg.node).unwrap();
        set_eth_config(&cli.flags, &mut cfg.eth).unwrap();
        (cli, cfg)
    };
    // --permissioned and --exitwhensynced are ported (bin/geth/src/permission_service.rs,
    // `spawn_exit_when_synced`), so they are no longer refused
    for args in [vec!["--permissioned"], vec!["--exitwhensynced"]] {
        let (cli, cfg) = cfg_of(&args);
        assert!(refuse_unported_flags(&cli.flags, &cfg).is_ok(), "{args:?} must not be refused");
    }
    // raft is ported: its flags and a raft node's datadir are no longer refused, only
    // --exitwhensynced with --raft has Go's own message
    for args in [vec!["--raft"], vec!["--raftblocktime", "50"], vec!["--raftjoinexisting", "2"], vec!["--raftport", "50401"], vec!["--raftdnsenable"], vec!["--raftlogdir", "/x"]] {
        let (cli, cfg) = cfg_of(&args);
        assert!(refuse_unported_flags(&cli.flags, &cfg).is_ok(), "{args:?}");
    }
    let (cli, cfg) = cfg_of(&["--raft", "--exitwhensynced"]);
    assert_eq!(refuse_unported_flags(&cli.flags, &cfg).unwrap_err(), "raft consensus does not support --exitwhensynced");
    let d = std::env::temp_dir().join(format!("quorum-geth-raft-{}", std::process::id()));
    std::fs::create_dir_all(d.join("raft-wal")).unwrap();
    let (cli, cfg) = cfg_of(&["--datadir", d.to_str().unwrap()]);
    assert!(refuse_unported_flags(&cli.flags, &cfg).is_ok());
    let _ = std::fs::remove_dir_all(&d);
}

/// Go `geth()`: `--raft --exitwhensynced` is fatal after the raft service was registered and before the node
/// starts (so a raft node that has its peers list and is otherwise valid ends with Go's own text, exit 1).
#[test]
fn raft_with_exitwhensynced_is_fatal_after_the_raft_service_registration() {
    let key = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";
    let pubkey = quorum_crypto::hex_to_ecdsa(key).unwrap().public_key();
    let id = hex::encode(&quorum_crypto::from_ecdsa_pub(&pubkey)[1..]);
    let dir = std::env::temp_dir().join(format!("quorum-geth-raft-xws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("static-nodes.json"), format!("[\"enode://{id}@127.0.0.1:30303?discport=0&raftport=50401\"]")).unwrap();
    let run = |extra: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_geth"))
            .args(["--datadir", dir.to_str().unwrap(), "--nodekeyhex", key, "--raft", "--port", "0", "--nodiscover", "--ipcdisable", "--nat", "none"])
            .args(extra)
            .env("PRIVATE_CONFIG", "ignore")
            .output()
            .unwrap()
    };
    let out = run(&["--exitwhensynced"]);
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Fatal: raft consensus does not support --exitwhensynced"), "{stderr}");
    assert!(stdout.contains("Fatal: raft consensus does not support --exitwhensynced"), "{stdout}");
    // a raft node without the peers list: the raft service fails first, with its own message
    let _ = std::fs::remove_file(dir.join("static-nodes.json"));
    let out = run(&["--exitwhensynced"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("Raft-based consensus requires either"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}
