//! The command line of a QBFT pod (the one the owner's image replaces Go with): `geth init` on
//! every start, then the node line below, with `PRIVATE_CONFIG=ignore` and a genesis of this shape
//! (`fixtures/owner-genesis.json`: forks to constantinople, maxCodeSizeConfig, txnSizeLimit, qbft
//! policy 0 / epoch 30000 / ceil2Nby3Block 0 / blockperiodseconds 10 / emptyblockperiodseconds 60).
//! Every flag of the line is checked against Go 24.4.1 (see the notes next to the assertions).

use clap::Parser;
use quorum_geth::config::{default_node_config, set_eth_config, set_node_config, EthConfig};
use quorum_geth::flags::{normalize_args, Cli};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const GENESIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/owner-genesis.json");
const GENESIS_HASH: &str = "0x667ab25d115bb1fc908d38055b1f1cdbf5016437c2cffda712a1e483ea582fc2";

/// The pod's node line (shell quoting removed, `$POD_IP` substituted), with the ports as given.
fn node_line(datadir: &str, pod_ip: &str, port: u16, http: u16, ws: u16, pprof: u16) -> Vec<String> {
    let (port, http, ws, pprof) = (port.to_string(), http.to_string(), ws.to_string(), pprof.to_string());
    let apis = "admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul";
    let nat = format!("extip:{pod_ip}");
    let mut v: Vec<String> = Vec::new();
    for a in [
        "--datadir", datadir, "--nodiscover", "--ipcdisable", "--allow-insecure-unlock", "--nat", &nat, "--verbosity", "3", "--istanbul.blockperiod", "5", "--mine",
        "--miner.threads", "1", "--miner.gasprice", "0", "--emitcheckpoints", "--txpool.lifetime", "0h10m0s", "--syncmode", "full", "--nousb", "--metrics", "--pprof",
        "--pprof.addr", "0.0.0.0", "--pprof.port", &pprof, "--networkid", "10", "--port", &port, "--http", "--http.addr", "0.0.0.0", "--http.port", &http,
        "--http.corsdomain", "*", "--http.vhosts", "*", "--http.api", apis, "--ws", "--ws.addr", "0.0.0.0", "--ws.port", &ws, "--ws.origins", "*", "--ws.api", apis,
    ] {
        v.push(a.to_string());
    }
    v
}

fn parse(args: &[String]) -> Cli {
    let mut v = vec!["geth".to_string()];
    v.extend(args.iter().cloned());
    Cli::parse_from(normalize_args(v))
}

#[test]
fn the_pod_line_parses_and_configures_like_go() {
    let cli = parse(&node_line("/data/quorum", "10.1.2.3", 30303, 8545, 8546, 9545));
    let f = &cli.flags;
    assert!(cli.command.is_none());
    // flags with no effect on a node beyond a log line or a switch (Go: deprecated / accepted)
    assert_eq!(f.nousb, Some(true));
    assert_eq!(f.metrics, Some(true));
    assert_eq!(f.pprof, Some(true));
    assert_eq!(f.pprof_addr.as_deref(), Some("0.0.0.0"));
    assert_eq!(f.pprof_port, Some(9545));
    assert_eq!(f.emitcheckpoints, Some(true));
    assert_eq!(f.istanbul_blockperiod, Some(5));

    let mut n = default_node_config();
    set_node_config(f, &mut n).unwrap();
    assert_eq!(n.data_dir, "/data/quorum");
    assert!(n.p2p.no_discovery);
    assert_eq!(n.ipc_path, "");
    assert!(n.insecure_unlock_allowed);
    assert_eq!(n.p2p.listen_addr, ":30303");
    assert_eq!(n.http_host, "0.0.0.0");
    assert_eq!(n.http_port, 8545);
    assert_eq!(n.http_cors, vec!["*"]);
    assert_eq!(n.http_virtual_hosts, vec!["*"]);
    // `db`, `shh` and `quorum` are not modules of this build (Go 24.4.1 does not have them either):
    // they are accepted in the list and reported as unavailable, never fatal
    assert_eq!(n.http_modules.len(), 12);
    assert_eq!(n.ws_host, "0.0.0.0");
    assert_eq!(n.ws_port, 8546);
    assert_eq!(n.ws_origins, vec!["*"]);
    assert_eq!(n.ws_modules.len(), 12);

    let mut e = EthConfig::default();
    set_eth_config(f, &mut e).unwrap();
    assert_eq!(e.network_id, 10, "--networkid is independent of the genesis chainId (1337)");
    assert_eq!(e.sync_mode, "full");
    assert!(e.mine);
    assert!(e.miner_gas_price.is_zero());
    assert_eq!(e.tx_pool.lifetime, Duration::from_secs(600));
    assert!(e.emit_checkpoints);
    assert_eq!(e.istanbul_block_period, Some(5));
}

#[test]
fn genesis_block_period_wins_over_the_deprecated_flag() {
    // Go `setIstanbul` stores the flag, then `CreateConsensusEngine`'s `setBFTConfig` overwrites the
    // block period with the genesis value whenever that is non-zero
    let mut icfg = quorum_istanbul::Config::default();
    icfg.block_period = 5; // --istanbul.blockperiod 5
    let genesis: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(GENESIS).unwrap()).unwrap();
    let chain: quorum_params::ChainConfig = serde_json::from_value(genesis["config"].clone()).unwrap();
    let qbft = chain.qbft.clone().expect("qbft in the genesis");
    quorum_geth::ethereum::set_bft_config(&mut icfg, qbft.bft.as_ref().unwrap());
    assert_eq!(icfg.block_period, 10);
    assert_eq!(icfg.empty_block_period, 60);
    assert_eq!(icfg.epoch, 30000);
    // with no genesis value the flag stays
    let mut icfg = quorum_istanbul::Config::default();
    icfg.block_period = 5;
    let mut bft = qbft.bft.clone().unwrap();
    bft.block_period_seconds = 0;
    quorum_geth::ethereum::set_bft_config(&mut icfg, &bft);
    assert_eq!(icfg.block_period, 5);
}

fn geth() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geth"));
    c.env("PRIVATE_CONFIG", "ignore");
    c
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("owner-line-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn http(addr: &str, req: &str) -> Option<String> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    s.write_all(req.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

fn rpc(port: u16, method: &str, params: &str) -> Option<String> {
    let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    let req = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
    http(&format!("127.0.0.1:{port}"), &req)
}

struct Running(Child, PathBuf);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn init(datadir: &Path) -> std::process::Output {
    geth().arg("--datadir").arg(datadir).arg("init").arg(GENESIS).output().unwrap()
}

#[test]
fn init_twice_then_start_with_the_pod_line() {
    let dir = tmpdir("start");
    let dd = dir.join("quorum");
    // the pod runs init on every start: a second init on the same datadir with the same genesis succeeds
    for round in 0..2 {
        let o = init(&dd);
        assert!(o.status.success(), "init #{round}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(String::from_utf8_lossy(&o.stderr).contains(GENESIS_HASH.trim_start_matches("0x")) || String::from_utf8_lossy(&o.stderr).contains("Successfully wrote genesis state"));
    }
    // static peers by DNS name, as the pod copies them. Node-level difference from Go
    // (KNOWN-ISSUES.md #2): Go rejects an unresolvable name ("Node URL ...") and never looks
    // it up again; quorum-rs keeps the hostname in the static set and retries the lookup with
    // a bounded backoff, so the node still starts here and picks the peer up once DNS is
    // ready. The test proves the retry (not just start-up) below from the node's own log.
    let key = "0e116153e85ea2ade1a2f31912a7eebad25df76d23b3bd3c3f72cb0ef23bf6c6db16965b0d0aadb92a71c8f924ae123f99c6b96bd9971458667ba20d686cf69f";
    std::fs::write(dd.join("static-nodes.json"), format!(r#"["enode://{key}@no-such-validator-0.invalid.svc.cluster.local:30303?discport=0"]"#)).unwrap();

    let (port, http_port, ws, pprof) = (free_port(), free_port(), free_port(), free_port());
    let mut line = node_line(dd.to_str().unwrap(), "127.0.0.1", port, http_port, ws, pprof);
    // This test only: raise the log verbosity to trace so the DNS retry of the static peer
    // is visible ("Resolving node failed"). The pod line's own --verbosity 3 is kept; as
    // with any repeated flag (checked above) the last occurrence wins.
    line.push("--verbosity".to_string());
    line.push("5".to_string());
    let log = dir.join("geth.log");
    let child = geth().args(&line).stdout(Stdio::null()).stderr(std::fs::File::create(&log).unwrap()).spawn().unwrap();
    let run = Running(child, dir.clone());

    // up: the RPC answers with the genesis block of the owner's genesis
    let start = Instant::now();
    let block0 = loop {
        if let Some(r) = rpc(http_port, "eth_getBlockByNumber", r#"["0x0",false]"#) {
            if r.contains("\"hash\"") {
                break r;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(90), "node did not come up:\n{}", std::fs::read_to_string(&log).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(block0.contains(GENESIS_HASH), "{block0}");
    // `--networkid 10` while the genesis chainId is 1337
    assert!(rpc(http_port, "net_version", "[]").unwrap().contains("\"10\""));
    assert!(rpc(http_port, "eth_chainId", "[]").unwrap().contains("0x539"));
    // `--pprof` serves the metrics Prometheus scrapes (`--metrics` switched collection on)
    let prom = http(&format!("127.0.0.1:{pprof}"), "GET /debug/metrics/prometheus HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").expect("pprof port");
    assert!(prom.starts_with("HTTP/1.1 200"), "{}", &prom[..prom.len().min(200)]);
    assert!(prom.contains("# TYPE "), "no metrics in the prometheus page");
    // WebSocket port listens
    assert!(TcpStream::connect(format!("127.0.0.1:{ws}")).is_ok());
    // the unresolvable static peer does not stop the node: the log has the pod's lines
    std::thread::sleep(Duration::from_millis(500));
    let text = std::fs::read_to_string(&log).unwrap();
    for needle in [
        "Starting pprof server",
        "Enabling metrics collection",
        "Option nousb is deprecated",
        "--istanbul.blockperiod is deprecated",
        "Found deprecated node list file",
        "Unavailable modules in HTTP API list",
        "Started P2P networking",
    ] {
        assert!(text.contains(needle), "log lacks {needle:?}:\n{text}");
    }
    // The unresolvable static peer is kept, not skipped: Go logs "Node URL ... no such host"
    // and never dials it; here the static set still contains it and the DNS lookup is tried
    // again on the next dial-history cycle (about 35 s; the retry delay is capped at the dial
    // history interval). Two "Resolving node failed" entries prove the retry rather than a
    // one-time lookup.
    assert!(!text.contains("Node URL"), "unresolvable static peer was rejected at parse time:\n{text}");
    let retry_start = Instant::now();
    loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.matches("Resolving node failed").count() >= 2 {
            assert!(text.contains("static=1"), "the unresolved static peer must stay in the static set:\n{text}");
            break;
        }
        assert!(
            retry_start.elapsed() < Duration::from_secs(70),
            "unresolvable static peer was not retried within 70 s (lookups logged: {}):\n{text}",
            text.matches("Resolving node failed").count()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    drop(run);
}

#[test]
fn removedb_without_a_terminal_like_go() {
    let dir = tmpdir("removedb");
    let dd = dir.join("quorum");
    assert!(init(&dd).status.success());
    let chaindata = dd.join("geth/chaindata");
    let files = |p: &Path| std::fs::read_dir(p).map(|r| r.flatten().filter(|e| e.path().is_file()).count()).unwrap_or(0);
    assert!(files(&chaindata) > 0);

    let run = |input: &str| {
        let mut c = geth().arg("--datadir").arg(&dd).arg("removedb").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    };
    // no input at all: Go's prompt fails with EOF, exit 1, nothing deleted
    let o = run("");
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Fatal: EOF"));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Remove full node state database ("));
    assert!(files(&chaindata) > 0);
    // "n" answers skip; the end of input at the next question is the same EOF
    let o = run("n\nn\nn\n");
    assert_eq!(o.status.code(), Some(0));
    assert!(files(&chaindata) > 0);
    // a "y" removes the files of the folder (sub-folders stay), then the next question hits EOF
    let o = run("y\n");
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(files(&chaindata), 0);
    assert!(String::from_utf8_lossy(&o.stderr).contains("Database successfully deleted"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The chart renders `--allow-insecure-unlock` twice when `account.unlock` is set, next to
/// `--unlock 0 --password <file>`. urfave/cli v1 (Go's `flag` package) lets every occurrence set
/// the value: the last one wins, no repeated flag is an error.
#[test]
fn a_repeated_flag_is_accepted_and_the_last_one_wins() {
    let mut line = node_line("/data/quorum", "10.1.2.3", 30303, 8545, 8546, 9545);
    for a in ["--unlock", "0", "--allow-insecure-unlock", "--password", "/etc/quorum/pw.txt"] {
        line.push(a.to_string());
    }
    let cli = parse(&line);
    assert_eq!(cli.flags.unlock.as_deref(), Some("0"));
    assert_eq!(cli.flags.allow_insecure_unlock, Some(true));
    assert_eq!(cli.flags.password.as_deref(), Some("/etc/quorum/pw.txt"));

    // scalars: the last occurrence wins, as `--networkid 5 --networkid 7` does in Go (NetworkId = 7)
    let args = |v: &[&str]| {
        let mut a = vec!["geth".to_string()];
        a.extend(v.iter().map(|s| s.to_string()));
        Cli::try_parse_from(normalize_args(a))
    };
    let cli = args(&["--networkid", "5", "--networkid", "7", "--allow-insecure-unlock", "--allow-insecure-unlock", "--http.port", "1", "-http.port", "2"]).expect("repeated flags parse");
    assert_eq!(cli.flags.networkid, Some(7));
    assert_eq!(cli.flags.http_port, Some(2));
    assert_eq!(cli.flags.allow_insecure_unlock, Some(true));
    // a bool given as `--flag=false` after `--flag`: Go's flag package takes the last value
    let cli = args(&["--allow-insecure-unlock", "--allow-insecure-unlock=false"]).unwrap();
    assert_eq!(cli.flags.allow_insecure_unlock, Some(false));
}

/// urfave/cli v1 exits 1 on an unknown flag, a bad or missing value and an unknown command (clap's
/// own exit code is 2); `--help` and a command that works exit 0.
#[test]
fn parse_errors_exit_with_one_like_go() {
    let run = |args: &[&str]| geth().args(args).output().unwrap();
    for (args, text) in [
        (&["--no-such-flag", "version"][..], "no-such-flag"),
        (&["--networkid", "abc", "version"][..], "networkid"),
        (&["--networkid"][..], "networkid"),
        (&["nosuchcommand"][..], "nosuchcommand"),
    ] {
        let o = run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(String::from_utf8_lossy(&o.stderr).contains(text), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }
    // repeated flags are not an error, whatever follows
    let o = run(&["--allow-insecure-unlock", "--allow-insecure-unlock", "--networkid", "5", "--networkid", "7", "version"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(run(&["--help"]).status.code(), Some(0));
}

/// Go reads `--nodiscover` with `ctx.GlobalIsSet`: given at all, whatever its value, it disables
/// discovery (`--nodiscover=false` too; measured on the Go 24.4.1 binary: `NoDiscovery = true`).
#[test]
fn nodiscover_false_still_disables_discovery_like_go() {
    for (arg, set) in [("--nodiscover=false", true), ("--nodiscover", true), ("--nodiscover=true", true), ("--maxpeers=3", false)] {
        let cli = parse(&[arg.to_string()]);
        let mut n = default_node_config();
        set_node_config(&cli.flags, &mut n).unwrap();
        assert_eq!(n.p2p.no_discovery, set, "{arg}");
    }
}
