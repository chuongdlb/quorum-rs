//! The sub-commands and the main command (Go `cmd/geth/chaincmd.go`, `accountcmd.go`,
//! `consolecmd.go`/`main.go`).

use crate::config::dump_config;
use crate::ethereum::Ethereum;
use crate::flags::{AccountCmd, Flags};
use crate::run::{fatal, make_config_node};
use quorum_accounts::keystore::KeyStore;
use quorum_core::genesis::Genesis;
use std::io::{Read, Write};
use std::sync::Arc;

/// Go `getIsQuorum`: an unspecified `config.isQuorum` defaults to true.
fn get_is_quorum(raw: &[u8]) -> Result<bool, String> {
    let v: serde_json::Value = serde_json::from_slice(raw).map_err(|e| format!("invalid genesis file: {e}"))?;
    Ok(match v.get("config").and_then(|c| c.get("isQuorum")) {
        None | Some(serde_json::Value::Null) => true,
        Some(b) => b.as_bool().unwrap_or(true),
    })
}

/// Go `initGenesis`.
pub fn init_genesis(f: &Flags, path: &str) -> i32 {
    let raw = match std::fs::read(path) {
        Ok(r) => r,
        Err(e) => fatal(format!("Failed to read genesis file: open {path}: {}", quorum_node::errors::go_io_error(&e))),
    };
    let mut genesis = match Genesis::from_json(&raw) {
        Ok(g) => g,
        Err(e) => fatal(format!("invalid genesis file: {e}")),
    };
    let is_quorum = get_is_quorum(&raw).unwrap_or_else(|e| fatal(e));
    let cfg = match genesis.config.as_mut() {
        Some(c) => c,
        None => fatal("invalid genesis file: missing config"),
    };
    cfg.is_quorum = is_quorum;
    if let Err(e) = cfg.check_max_code_config_data() {
        fatal(format!("maxCodeSize data invalid: {e}"));
    }
    if cfg.is_quorum {
        if let Err(e) = cfg.check_transitions_data() {
            fatal(format!("transitions data invalid: {e}"));
        }
    }
    let (node, _) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    for name in ["chaindata", "lightchaindata"] {
        let db = match node.open_database(name, 0, 0, "", false) {
            Ok(d) => d,
            Err(e) => fatal(format!("Failed to open database: {e}")),
        };
        let res = quorum_core::genesis::setup_genesis_block(&db, Some(&mut genesis));
        if let Some(e) = res.err {
            fatal(format!("Failed to write genesis block: {e}"));
        }
        log::info!("Successfully wrote genesis state database={} hash={:?}", name, res.hash);
        let _ = node.close_database(&db);
    }
    let _ = node.close();
    0
}

/// A new password from the list or confirmed twice on the terminal (Go `GetPassPhraseWithList` of `account new`
/// and `account import`).
fn new_password(f: &Flags) -> String {
    crate::prompt::get_pass_phrase_with_list(
        "Your new account is locked with a password. Please give a password. Do not forget this password.",
        true,
        0,
        &crate::prompt::make_password_list(f),
    )
}

/// The keystore backend of the node. Use [`ks`] to reach the `KeyStore`.
fn keystore_of(node: &quorum_node::Node) -> Arc<dyn quorum_accounts::Backend> {
    let backends = node.account_manager().backends_of::<KeyStore>();
    backends.first().cloned().unwrap_or_else(|| fatal("Keystore is not available"))
}

fn ks(b: &Arc<dyn quorum_accounts::Backend>) -> &KeyStore {
    b.as_any().downcast_ref::<KeyStore>().unwrap_or_else(|| fatal("Keystore is not available"))
}

/// `geth account ...`
pub fn account(f: &Flags, cmd: &AccountCmd) -> i32 {
    // Go `accountImport`: the key file is read before the node is made
    let import_key = match cmd {
        AccountCmd::Import { args } => {
            let keyfile = args.first().cloned().unwrap_or_default();
            if keyfile.is_empty() {
                fatal("keyfile must be given as argument");
            }
            if let Err(e) = std::fs::File::open(&keyfile) {
                fatal(format!("Failed to load the private key: open {keyfile}: {}", quorum_node::errors::go_io_error(&e)));
            }
            Some(quorum_crypto::load_ecdsa(&keyfile).unwrap_or_else(|e| fatal(format!("Failed to load the private key: {e}"))))
        }
        _ => None,
    };
    // Go `accountUpdate` and `importWallet`: the arguments are checked before the node is made
    if let AccountCmd::Update { args } = cmd {
        if args.is_empty() {
            fatal("No accounts specified to update");
        }
    }
    let wallet_json = match cmd {
        AccountCmd::WalletImport { args } => {
            let keyfile = args.first().cloned().unwrap_or_default();
            if keyfile.is_empty() {
                fatal("keyfile must be given as argument");
            }
            Some(std::fs::read(&keyfile).unwrap_or_else(|e| fatal(format!("Could not read wallet file: open {keyfile}: {}", quorum_node::errors::go_io_error(&e)))))
        }
        _ => None,
    };
    // Go `accountCreate` does not make a node: it reads the configuration and stores the key
    // in the key directory, so it neither locks the datadir nor creates anything else in it
    if let AccountCmd::New = cmd {
        return account_create(f);
    }
    let (node, _) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    let code = match cmd {
        AccountCmd::List => {
            let mut index = 0;
            for w in node.account_manager().wallets() {
                for a in w.accounts() {
                    println!("Account #{}: {{{}}} {}", index, hex::encode(a.address.as_bytes()), a.url);
                    index += 1;
                }
            }
            0
        }
        AccountCmd::New => unreachable!("handled above"),
        AccountCmd::Update { args } => {
            let kb = keystore_of(&node);
            // Go `accountUpdate`: the password is always asked for (`--password` is not declared by the command)
            for addr in args {
                let (account, old_password) = unlock_account(ks(&kb), addr, 0, &[]);
                let new_password = crate::prompt::get_pass_phrase_with_list("Please give a new password. Do not forget this password.", true, 0, &[]);
                if let Err(e) = ks(&kb).update(&account, &old_password, &new_password) {
                    fatal(format!("Could not update the account: {e}"));
                }
            }
            0
        }
        AccountCmd::WalletImport { .. } => {
            let key_json = wallet_json.expect("the wallet was read above");
            let kb = keystore_of(&node);
            let passphrase = crate::prompt::get_pass_phrase_with_list("", false, 0, &crate::prompt::make_password_list(f));
            match ks(&kb).import_pre_sale_key(&key_json, &passphrase) {
                Ok(a) => {
                    println!("Address: {{{}}}", hex::encode(a.address.as_bytes()));
                    0
                }
                Err(e) => fatal(e),
            }
        }
        AccountCmd::Import { .. } => {
            let key = import_key.expect("the key was read above");
            let kb = keystore_of(&node);
            let pw = new_password(f);
            match ks(&kb).import_ecdsa(&key, &pw) {
                Ok(a) => {
                    println!("Address: {{{}}}", hex::encode(a.address.as_bytes()));
                    0
                }
                Err(e) => fatal(format!("Could not create the account: {e}")),
            }
        }
    };
    let _ = node.close();
    code
}

/// Go `accountCreate`.
fn account_create(f: &Flags) -> i32 {
    let mut cfg = crate::config::GethConfig::new();
    if let Some(file) = &f.config {
        crate::config::load_config(file, &mut cfg).unwrap_or_else(|e| fatal(e));
    }
    crate::config::set_node_config(f, &mut cfg.node).unwrap_or_else(|e| fatal(e));
    let (scrypt_n, scrypt_p, keydir) = cfg.node.account_config().unwrap_or_else(|e| fatal(format!("Failed to read configuration: {e}")));
    let pw = new_password(f);
    match quorum_accounts::keystore::store_key(&keydir, &pw, scrypt_n, scrypt_p) {
        Ok(a) => {
            println!("\nYour new key was generated\n");
            println!("Public address of the key:   {}", a.address.hex());
            println!("Path of the secret key file: {}\n", a.url.path);
            println!("- You can share your public address with anyone. Others need it to interact with you.");
            println!("- You must NEVER share the secret key with anyone! The key controls access to your funds!");
            println!("- You must BACKUP your key file! Without the key, it's impossible to access account funds!");
            println!("- You must REMEMBER your password! Without the password, it's impossible to decrypt the key!\n");
            0
        }
        Err(e) => fatal(format!("Failed to create account: {e}")),
    }
}

/// Go `importBatchSize`.
const IMPORT_BATCH_SIZE: usize = 2500;

/// Go `missingBlocks`: the blocks of the batch from the first one the chain does not have.
fn missing_blocks<'a>(chain: &quorum_core::blockchain::BlockChain, blocks: &'a [Arc<quorum_types::Block>]) -> &'a [Arc<quorum_types::Block>] {
    let head = chain.current_block();
    for (i, block) in blocks.iter().enumerate() {
        // If we're behind the chain head, only check block, state is available at head
        if head.number_u64() > block.number_u64() {
            if !chain.has_block(&block.hash(), block.number_u64()) {
                return &blocks[i..];
            }
            continue;
        }
        // If we're above the chain head, state availability is a must
        if !chain.has_block_and_state(&block.hash(), block.number_u64()) {
            return &blocks[i..];
        }
    }
    &[]
}

/// Go `utils.MakeChain(.., useExist = true)`: the database must have a genesis block already.
fn require_genesis(node: &Arc<quorum_node::Node>, cfg: &crate::config::GethConfig) {
    let db = node
        .open_database_with_freezer("chaindata", cfg.eth.database_cache, cfg.eth.database_handles as usize, &cfg.eth.database_freezer, "eth/db/chaindata/", false)
        .unwrap_or_else(|e| fatal(format!("Could not open database: {e}")));
    let stored = quorum_ethdb::rawdb::read_canonical_hash(&*db, 0);
    let _ = node.close_database(&db);
    if stored == quorum_common::Hash::default() {
        fatal("No existing genesis");
    }
}

/// Go `importChain`.
pub fn import_chain(f: &Flags, files: &[String]) -> i32 {
    if files.is_empty() {
        fatal("This command requires an argument.");
    }
    let (node, cfg) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    warn_unported_flags(f, &cfg);
    require_genesis(&node, &cfg);
    let eth = Ethereum::new(&node, &cfg.eth, None).unwrap_or_else(|e| fatal(e));
    let start = std::time::Instant::now();
    // Go logs the error of a file and goes on with the next one; the last error is the result
    let mut import_err: Option<String> = None;
    for file in files {
        if let Err(e) = import_file(&eth, file) {
            if files.len() == 1 {
                log::error!("Import error err=\"{e}\"");
            } else {
                log::error!("Import error file={file} err=\"{e}\"");
            }
            import_err = Some(e);
        }
    }
    println!("Import done in {}.\n", quorum_common::duration::Duration::from(start.elapsed()));
    use quorum_node::Lifecycle;
    let _ = eth.stop();
    let _ = node.close();
    match import_err {
        // Go returns the error to `main`, which prints it and leaves with 1
        Some(e) => {
            eprintln!("{e}");
            1
        }
        None => 0,
    }
}

/// Go `utils.ImportChain` for one file: the file is streamed (gzip unwrapped for `.gz`) and imported
/// in batches of 2500 blocks, so that the memory does not grow with the size of the file.
fn import_file(eth: &Ethereum, file: &str) -> Result<(), String> {
    let fh = std::fs::File::open(file).map_err(|e| format!("open {file}: {}", quorum_node::errors::go_io_error(&e)))?;
    let reader: Box<dyn Read> = if file.ends_with(".gz") { Box::new(flate2::read::GzDecoder::new(std::io::BufReader::new(fh))) } else { Box::new(std::io::BufReader::with_capacity(1 << 20, fh)) };
    let mut stream = quorum_rlp::Stream::new(reader, 0);
    let mut n = 0usize;
    let mut batch_no = 0usize;
    loop {
        let mut blocks: Vec<Arc<quorum_types::Block>> = Vec::with_capacity(IMPORT_BATCH_SIZE);
        while blocks.len() < IMPORT_BATCH_SIZE {
            match stream.decode::<quorum_types::Block>() {
                Err(quorum_rlp::Error::Eof) => break,
                Err(e) => return Err(format!("at block {n}: {e}")),
                Ok(b) => {
                    // don't import first block
                    if b.number_u64() == 0 {
                        continue;
                    }
                    blocks.push(Arc::new(b));
                    n += 1;
                }
            }
        }
        if blocks.is_empty() {
            return Ok(());
        }
        let missing = missing_blocks(&eth.blockchain, &blocks);
        if missing.is_empty() {
            log::info!("Skipping batch as all blocks present batch={} first={:#x} last={:#x}", batch_no, blocks[0].hash(), blocks[blocks.len() - 1].hash());
            batch_no += 1;
            continue;
        }
        if let (_, Err(e)) = eth.blockchain.insert_chain(missing) {
            return Err(format!("invalid block {n}: {e}"));
        }
        batch_no += 1;
    }
}

/// Go `exportChain`.
pub fn export_chain(f: &Flags, file: &str, first: Option<u64>, last: Option<u64>) -> i32 {
    let (node, cfg) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    require_genesis(&node, &cfg);
    let eth = Ethereum::new(&node, &cfg.eth, None).unwrap_or_else(|e| fatal(e));
    let start = std::time::Instant::now();
    let mut out = std::fs::File::create(file).unwrap_or_else(|e| fatal(format!("Export error: open {file}: {}", quorum_node::errors::go_io_error(&e))));
    let res = match (first, last) {
        (None, None) => eth.blockchain.export(&mut out),
        (Some(a), Some(b)) => eth.blockchain.export_n(&mut out, a, b),
        _ => fatal("Export error: both first and last block number must be given"),
    };
    if let Err(e) = res {
        fatal(format!("Export error: {e}"));
    }
    println!("Export done in {}", quorum_common::duration::Duration::from(start.elapsed()));
    use quorum_node::Lifecycle;
    let _ = eth.stop();
    let _ = node.close();
    0
}

/// Go `removeDB` (cmd/geth/dbcmd.go): asks, per database, whether to remove it. The answers are
/// read from stdin one line per question; at the end of the input a question is a fatal `EOF`
/// (as Go's prompter does), so a script has to feed `y` lines (`yes | geth removedb`).
pub fn removedb(f: &Flags) -> i32 {
    let (node, cfg) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    // Remove the full node state database
    let path = node.resolve_path("chaindata");
    if std::path::Path::new(&path).exists() {
        confirm_and_remove_db(&path, "full node state database");
    } else {
        log::info!("Full node state database missing path={}", path);
    }
    // Remove the full node ancient database
    let freezer = cfg.eth.database_freezer.clone();
    let path = if freezer.is_empty() {
        std::path::Path::new(&node.resolve_path("chaindata")).join("ancient").to_string_lossy().into_owned()
    } else if !std::path::Path::new(&freezer).is_absolute() {
        node.resolve_path(&freezer)
    } else {
        freezer
    };
    if std::path::Path::new(&path).exists() {
        confirm_and_remove_db(&path, "full node ancient database");
    } else {
        log::info!("Full node ancient database missing path={}", path);
    }
    // Remove the light node database
    let path = node.resolve_path("lightchaindata");
    if std::path::Path::new(&path).exists() {
        confirm_and_remove_db(&path, "light node database");
    } else {
        log::info!("Light node database missing path={}", path);
    }
    0
}

/// Go `prompt.Stdin.PromptConfirm` on a non-terminal stdin: the prompt goes to stdout, one line
/// is read; an answer starting with `y`/`Y` confirms even when the line ended at the end of the
/// input, any other answer is a refusal unless the read itself failed (`EOF`).
fn prompt_confirm(prompt: &str) -> Result<bool, String> {
    use std::io::{BufRead, Write};
    print!("{prompt} [y/n] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    let at_eof = n == 0 || !line.ends_with('\n');
    let input = line.trim();
    if input.chars().next().map_or(false, |c| c.to_ascii_uppercase() == 'Y') {
        return Ok(true);
    }
    if at_eof {
        return Err("EOF".into());
    }
    Ok(false)
}

/// Go `confirmAndRemoveDB`: removes the files directly inside `database` (sub-folders stay).
fn confirm_and_remove_db(database: &str, kind: &str) {
    match prompt_confirm(&format!("Remove {kind} ({database})?")) {
        Err(e) => fatal(e),
        Ok(false) => log::info!("Database deletion skipped path={}", database),
        Ok(true) => {
            let start = std::time::Instant::now();
            if let Ok(rd) = std::fs::read_dir(database) {
                let mut names: Vec<_> = rd.flatten().collect();
                names.sort_by_key(|e| e.file_name());
                for e in names {
                    if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            log::info!("Database successfully deleted path={} elapsed={}", database, quorum_common::format::PrettyDuration(start.elapsed().into()));
        }
    }
}

pub fn version() -> i32 {
    println!("Geth");
    println!("Version: {}", quorum_params::VERSION_WITH_META);
    println!("Quorum Version: {}", quorum_params::QUORUM_VERSION);
    // Go prints `runtime.GOARCH` and `runtime.GOOS`
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        a => a,
    };
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    };
    println!("Architecture: {arch}");
    println!("Operating System: {os}");
    0
}

/// Go `dumpConfig`: the configuration goes to the file of the first argument (created or truncated, mode
/// 0644, nothing is printed), else to stdout.
pub fn dumpconfig(f: &Flags, args: &[String]) -> i32 {
    let (node, cfg) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    let out = dump_config(&cfg);
    match args.first() {
        None => {
            print!("{out}");
            let _ = std::io::stdout().flush();
        }
        Some(path) => {
            use std::os::unix::fs::OpenOptionsExt;
            let r = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o644).open(path).and_then(|mut file| file.write_all(out.as_bytes()));
            if let Err(e) = r {
                // the error of `OpenFile` is returned by the command: the app prints it as `Fatal`-less text, exit 1
                eprintln!("{}", go_open_error(path, &e));
                let _ = node.close();
                return 1;
            }
        }
    }
    let _ = node.close();
    0
}

fn go_open_error(path: &str, e: &std::io::Error) -> String {
    format!("open {path}: {}", quorum_node::errors::go_io_error(e))
}

/// The main command: builds the node and runs until interrupted (Go `geth`).
pub fn geth(f: &Flags) -> i32 {
    use quorum_node::Lifecycle;
    let sigfd = install_signals();
    let (node, cfg) = make_config_node(f).unwrap_or_else(|e| fatal(e));
    // Go `StartNode`: the goroutine that closes the node on SIGINT / SIGTERM runs from the moment the
    // node is started, also while `startNode` still waits (the permission service's `AfterStart`)
    spawn_signal_closer(node.clone(), sigfd);
    // Go `startNode`: `log.DoEmitCheckpoints = ctx.GlobalBool(utils.EmitCheckpointsFlag.Name)`
    quorum_log::DO_EMIT_CHECKPOINTS.store(f.emitcheckpoints.unwrap_or(false), std::sync::atomic::Ordering::SeqCst);
    // Go `prepare`: metrics export and the process metrics collector
    crate::monitoring::setup_metrics(f);
    // Quorum (Go `makeFullNode`): the connection to the private transaction manager is initialised
    // a second time before the Ethereum service is registered (the PTM sees both probes)
    crate::run::initialise_privacy(f).unwrap_or_else(|e| fatal(format!("Error initialising Private Transaction Manager: {e}")));
    let eth = Ethereum::new_with_network(&node, &cfg.eth, None).unwrap_or_else(|e| fatal(e));
    // Quorum (Go `makeConfigNode`): permissioning for the qlight P2P server
    if cfg.eth.quorum_light_server && f.qlight_server_p2p_permissioning.is_some() {
        let prefix = f.qlight_server_p2p_permissioning_prefix.clone().unwrap_or_else(|| "qlight".to_string());
        let fbp = quorum_p2p::permission::FileBasedPermissioning::with_prefix(&prefix);
        if let Some(q) = node.qserver() {
            q.set_is_node_permissioned(Arc::new(move |n, name, current, datadir, direction| fbp.is_node_permissioned_enode(n, name, current, datadir, direction)));
        }
    }
    node.register_apis(eth.apis());
    node.register_lifecycle(eth.clone() as Arc<dyn Lifecycle>);
    // Quorum: `if cfg.Node.IsPermissionEnabled() { utils.RegisterPermissionService(stack, ctx.Bool(utils.RaftDNSEnabledFlag.Name), backend.ChainConfig().ChainID) }`
    let permission_ctrl = if node.is_permission_enabled() {
        let chain_id = eth.blockchain.config().chain_id;
        Some(crate::permission_service::register_permission_service(&node, &eth, f.raftdnsenable.unwrap_or(false), chain_id).unwrap_or_else(|e| fatal(e)))
    } else {
        None
    };
    // Quorum: `if ctx.GlobalBool(utils.RaftModeFlag.Name) && !cfg.Eth.QuorumLightClient.Enabled()`
    if f.raft.unwrap_or(false) && !cfg.eth.quorum_light_client.enabled() {
        register_raft_service(&node, f, &cfg, &eth);
    }
    // Quorum: `if private.IsQuorumPrivacyEnabled() { utils.RegisterExtensionService(stack, eth) }`
    if quorum_private::is_quorum_privacy_enabled() {
        crate::extension_service::register_extension_service(&node, &eth, Some(crate::permission_service::core())).unwrap_or_else(|e| fatal(format!("Failed to register the Extension service: {e}")));
    }
    // Go `geth()`, after `makeFullNode` (so after the raft service was registered, which may fail first)
    if let Err(e) = refuse_unported_flags(f, &cfg) {
        fatal(e);
    }
    if let Err(e) = node.start() {
        fatal(format!("Error starting protocol stack: {e}"));
    }
    // Quorum (Go `startNode`)
    if cfg.eth.multitenancy && !node.plugin_manager().is_enabled(quorum_node::plugin::SECURITY_PLUGIN_INTERFACE_NAME) {
        fatal("multitenancy requires RPC Security Plugin to be configured");
    }
    crate::gauges::start(&eth);
    // unlock the accounts given with --unlock
    if let Some(list) = &f.unlock {
        unlock_accounts(&node, f, list);
    }
    // Spawn a standalone thread for status synchronization monitoring, close the node when
    // synchronization is complete if user required.
    if f.exitwhensynced.unwrap_or(false) {
        spawn_exit_when_synced(&eth);
    }
    // Quorum: checking if permissions is enabled and starting the permissions service
    if let Err(e) = crate::permission_service::after_node_start(&node, permission_ctrl.as_ref()) {
        fatal(e);
    }
    // Start auxiliary services if enabled
    if cfg.eth.mine {
        // Mining only makes sense if a full Ethereum node is running
        if cfg.eth.sync_mode == "light" {
            fatal("Light clients do not support mining");
        }
        // Set the gas price to the limits from the CLI and start mining
        eth.tx_pool.set_gas_price(cfg.eth.miner_gas_price);
        wait_for_first_consensus_peer(&node, &eth);
        if let Err(e) = eth.start_mining(cfg.eth.miner_threads) {
            fatal(format!("Failed to start mining: {e}"));
        }
    }
    // checks quorum features that depend on the ethereum service
    quorum_validate_eth_service(&eth, cfg.eth.raft_mode);
    // wait for SIGINT / SIGTERM (the closer thread closes the node)
    wait_closed()
}

/// How long a BFT validator with configured static peers waits for its first eth peer before it
/// starts proposing (W-4).
const FIRST_PEER_WAIT: std::time::Duration = std::time::Duration::from_millis(1000);

/// DEVIATION FROM GO (audit 4, W-4; accepted by the owner: "protocol level strict, node level
/// flexible"). Go starts mining right after `stack.Start()` with nothing that orders the first
/// proposal after the first peer: the PRE-PREPARE of block 1 is gossiped to the eth peers
/// registered at that instant, and Go's slower start-up (about 2 ms between the p2p server start
/// and the first proposal, against the 3 ms the first static dial needs) is what lets its first
/// proposal reach a peer in most starts. QBFT restarts the round-change timer of a validator in
/// `StateAcceptRequest` on every block proposal request, so under a steady transaction stream a
/// lost first PRE-PREPARE that reached nobody is not recovered (no F+1 ROUND-CHANGE). A BFT
/// (IBFT/QBFT) validator that has static peers therefore waits, for at most `FIRST_PEER_WAIT`,
/// until one of them is registered as an eth peer (the registration that makes it a gossip target
/// for consensus messages) before it starts the miner. Without static peers (a single validator)
/// it proposes at once; clique, raft and non-mining nodes are not affected. Only the moment at
/// which the validator starts sealing changes; every message it sends is one a Go node could send.
/// The stalls that remain are Go's own (see tests/w4_start_race.py).
fn wait_for_first_consensus_peer(node: &Arc<quorum_node::node::Node>, eth: &Arc<Ethereum>) {
    if eth.consensus.istanbul.is_none() {
        return;
    }
    let Some(handler) = eth.handler.as_ref() else { return };
    let own = quorum_p2p::enode::pubkey_to_id_v4(&node.get_node_key().public_key());
    if !node.config().static_nodes().iter().any(|n| n.id() != own) {
        return;
    }
    let started = std::time::Instant::now();
    while handler.peers.len() == 0 && started.elapsed() < FIRST_PEER_WAIT {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let peers = handler.peers.len();
    if peers > 0 {
        log::info!("Starting the miner after the first eth peer registered peers={} waited={:?}", peers, started.elapsed());
    } else {
        log::info!("Starting the miner without an eth peer, the wait for one timed out waited={:?}", started.elapsed());
    }
}

/// Go `utils.RegisterRaftService`: the flags are read here (not by `quorum_raft`), as in Go.
fn register_raft_service(node: &Arc<quorum_node::node::Node>, f: &Flags, cfg: &crate::config::GethConfig, eth: &Arc<Ethereum>) {
    let handler = eth.handler.as_ref().unwrap_or_else(|| fatal("raft: the Ethereum service has no protocol manager"));
    let join_existing_id = f.raftjoinexisting.unwrap_or(0);
    let raft_log_dir = if f.raftlogdir.is_some() { cfg.node.raft_log_dir.clone() } else { cfg.node.data_dir.clone() };
    let flags = quorum_raft::service::RaftFlags {
        block_time_millis: f.raftblocktime.unwrap_or(50),
        // Go: `joinExistingId > 0`, then `uint16(joinExistingId)`
        join_existing_id: if join_existing_id > 0 { join_existing_id as u16 } else { 0 },
        use_dns: f.raftdnsenable.unwrap_or(false),
        raft_port: f.raftport.unwrap_or(50400),
        raft_log_dir: std::path::PathBuf::from(raft_log_dir),
    };
    let rest = quorum_raft::service::RaftServiceConfig {
        raft_id: 0,
        raft_port: 0,
        join_existing: false,
        block_time: std::time::Duration::ZERO,
        blockchain: eth.blockchain.clone(),
        tx_pool: eth.tx_pool.clone(),
        downloader: handler.downloader.clone(),
        start_peers: Vec::new(),
        raft_log_dir: std::path::PathBuf::new(),
        use_dns: false,
        // Go `etherbase, _ := e.Etherbase()`
        etherbase: eth.etherbase().unwrap_or_default(),
        calc_gas_limit: eth.calc_gas_limit(),
        pending_logs: Some(eth.consensus_service_pending_logs_feed()),
        // Go `core.SetSyncStatus()` (permission)
        on_sync_status: Some(Arc::new(|| crate::permission_service::core().set_sync_status())),
    };
    if let Err(e) = quorum_raft::service::register_raft_service(node, &flags, node.config().static_nodes(), rest) {
        fatal(e);
    }
}

/// Go `quorumValidateEthService`: checks quorum features that depend on the ethereum service.
fn quorum_validate_eth_service(eth: &Ethereum, is_raft: bool) {
    let cc = eth.blockchain.config();
    if let Err(e) = validate_consensus(cc, is_raft) {
        fatal(e);
    }
    let supported = || quorum_private::p().map_or(false, |p| p.has_feature(quorum_private::engine::PRIVACY_ENHANCEMENTS));
    if let Err(e) = validate_privacy_enhancements(cc, supported) {
        fatal(e);
    }
}

/// Go `quorumValidateConsensus`: the node is killed if no consensus was configured.
pub fn validate_consensus(cc: &quorum_params::ChainConfig, is_raft: bool) -> Result<(), String> {
    let mut transition_algorithm_on_block_zero = false;
    cc.get_transition_value(&quorum_common::U256::ZERO, |t| {
        transition_algorithm_on_block_zero = t.algorithm.eq_ignore_ascii_case("ibft") || t.algorithm.eq_ignore_ascii_case("qbft");
    });
    if !transition_algorithm_on_block_zero && !is_raft && cc.istanbul.is_none() && cc.ibft.is_none() && cc.qbft.is_none() && cc.clique.is_none() {
        return Err("Consensus not specified. Exiting!!".into());
    }
    Ok(())
}

/// Go `quorumValidatePrivacyEnhancements`. Where Go dereferences a nil
/// `PrivacyEnhancementsEnabled` of a transition that has `PrivacyPrecompileEnabled` set it
/// panics (reachable from the genesis file via the CLI); this panics the same way.
pub fn validate_privacy_enhancements(cc: &quorum_params::ChainConfig, tm_supports: impl FnOnce() -> bool) -> Result<(), String> {
    let mut privacy_enhancements_block = cc.privacy_enhancements_block;
    for t in &cc.transitions {
        if t.privacy_precompile_enabled.is_some() {
            let enabled = t.privacy_enhancements_enabled.expect("panic: runtime error: invalid memory address or nil pointer dereference");
            if enabled {
                privacy_enhancements_block = t.block;
                break;
            }
        }
    }
    if let Some(b) = privacy_enhancements_block {
        log::info!("Privacy enhancements is configured to be enabled from block  height={}", b);
        if !tm_supports() {
            return Err("Cannot start quorum with privacy enhancements enabled while the transaction manager does not support it".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod validate_tests {
    use super::*;
    use quorum_params::{ChainConfig, Transition};

    #[test]
    fn consensus_must_be_specified() {
        let mut c = ChainConfig::default();
        assert_eq!(validate_consensus(&c, false).unwrap_err(), "Consensus not specified. Exiting!!");
        assert!(validate_consensus(&c, true).is_ok(), "raft");
        c.qbft = Some(Default::default());
        assert!(validate_consensus(&c, false).is_ok());
        // an ibft/qbft transition at block 0
        let mut c = ChainConfig::default();
        c.transitions = vec![Transition { block: Some(quorum_common::U256::ZERO), algorithm: "QBFT".into(), ..Default::default() }];
        assert!(validate_consensus(&c, false).is_ok());
        // a transition to another algorithm does not count
        c.transitions[0].algorithm = "clique".into();
        assert!(validate_consensus(&c, false).is_err());
    }

    #[test]
    fn privacy_enhancements_need_a_transaction_manager_that_supports_them() {
        let mut c = ChainConfig::default();
        // not configured: the transaction manager is not asked
        assert!(validate_privacy_enhancements(&c, || panic!("asked")).is_ok());
        // configured by block, not supported: the node is killed with Go's message
        c.privacy_enhancements_block = Some(quorum_common::U256::from(5u64));
        assert_eq!(
            validate_privacy_enhancements(&c, || false).unwrap_err(),
            "Cannot start quorum with privacy enhancements enabled while the transaction manager does not support it"
        );
        assert!(validate_privacy_enhancements(&c, || true).is_ok());
        // configured by a transition
        let mut c = ChainConfig::default();
        c.transitions = vec![Transition { block: Some(quorum_common::U256::from(7u64)), privacy_precompile_enabled: Some(true), privacy_enhancements_enabled: Some(true), ..Default::default() }];
        assert!(validate_privacy_enhancements(&c, || false).is_err());
        assert!(validate_privacy_enhancements(&c, || true).is_ok());
        // a transition with the enhancements off does not configure them
        c.transitions[0].privacy_enhancements_enabled = Some(false);
        assert!(validate_privacy_enhancements(&c, || panic!("asked")).is_ok());
    }

    /// Go panics with a nil pointer dereference when a transition sets `privacyPrecompileEnabled`
    /// but not `privacyEnhancementsEnabled`; the port panics too (not reachable from RPC; reachable
    /// from the genesis file at start-up).
    #[test]
    #[should_panic(expected = "nil pointer dereference")]
    fn nil_privacy_enhancements_enabled_panics_like_go() {
        let mut c = ChainConfig::default();
        c.transitions = vec![Transition { block: Some(quorum_common::U256::from(7u64)), privacy_precompile_enabled: Some(true), privacy_enhancements_enabled: None, ..Default::default() }];
        let _ = validate_privacy_enhancements(&c, || true);
    }
}

/// Go `startNode`: `--exitwhensynced` does not work with raft (fatal before the node starts).
/// The permissioning (`--permissioned`) and `--exitwhensynced` are supported; the `--qlight.*`
/// flags are not parsed at all (clap rejects them) until the qlight wiring.
pub fn refuse_unported_flags(f: &Flags, _cfg: &crate::config::GethConfig) -> Result<(), String> {
    // Go `startNode`: raft mode does not support --exitwhensynced
    if f.exitwhensynced.unwrap_or(false) && f.raft.unwrap_or(false) {
        return Err("raft consensus does not support --exitwhensynced".into());
    }
    Ok(())
}

/// The flags that are parsed but have no effect on a command that does not network (import).
fn warn_unported_flags(_f: &Flags, _cfg: &crate::config::GethConfig) {
}

static SIGNAL_PIPE_WR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    let fd = SIGNAL_PIPE_WR.load(std::sync::atomic::Ordering::SeqCst);
    if fd >= 0 {
        let b = 1u8;
        unsafe {
            libc::write(fd, &b as *const u8 as *const libc::c_void, 1);
        }
    }
}

/// Set when `--exitwhensynced` ended the run (the node is closed without a signal).
static EXIT_WHEN_SYNCED_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Go `startNode`: `if ctx.GlobalBool(utils.ExitWhenSyncedFlag.Name)`: waits for a downloader
/// `DoneEvent` whose latest block is less than 10 minutes old, logs it and closes the node (here
/// the main thread, woken through the signal pipe, closes it).
fn spawn_exit_when_synced(eth: &Arc<Ethereum>) {
    let Some(h) = &eth.handler else { return };
    let (rx, sub) = h.downloader.events.subscribe();
    let _ = std::thread::Builder::new().name("exit-when-synced".into()).spawn(move || {
        let _sub = sub;
        while let Ok(ev) = rx.recv() {
            let quorum_eth::downloader::Event::Done { latest: Some(latest) } = ev else { continue };
            let ts = std::time::UNIX_EPOCH + std::time::Duration::from_secs(latest.time);
            if std::time::SystemTime::now().duration_since(ts).map_or(true, |age| age < std::time::Duration::from_secs(600)) {
                log::info!("Synchronisation completed latestnum={} latesthash={} age={}", latest.number, latest.hash().hex(), quorum_common::format::PrettyAge(ts));
                EXIT_WHEN_SYNCED_DONE.store(true, std::sync::atomic::Ordering::SeqCst);
                let fd = SIGNAL_PIPE_WR.load(std::sync::atomic::Ordering::SeqCst);
                if fd >= 0 {
                    let b = 1u8;
                    unsafe {
                        libc::write(fd, &b as *const u8 as *const libc::c_void, 1);
                    }
                }
                return;
            }
        }
    });
}

/// Blocks until SIGINT or SIGTERM (a self-pipe: the handler only does an async-signal-safe write).
fn install_signals() -> libc::c_int {
    let mut fds = [0 as libc::c_int; 2];
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            fatal("cannot create the signal pipe");
        }
        SIGNAL_PIPE_WR.store(fds[1], std::sync::atomic::Ordering::SeqCst);
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
    }
    fds[0]
}

/// The exit code of the node's close, set by the thread of [`spawn_signal_closer`].
static CLOSED: (std::sync::Mutex<Option<i32>>, std::sync::Condvar) = (std::sync::Mutex::new(None), std::sync::Condvar::new());

fn spawn_signal_closer(node: Arc<quorum_node::Node>, rfd: libc::c_int) {
    let _ = std::thread::Builder::new().name("signal-closer".into()).spawn(move || {
        wait_for_signal(rfd);
        if !EXIT_WHEN_SYNCED_DONE.load(std::sync::atomic::Ordering::SeqCst) {
            log::info!("Got interrupt, shutting down...");
        }
        let code = match node.close() {
            Ok(()) => 0,
            Err(e) => {
                log::error!("Failed to close node err={}", e);
                1
            }
        };
        *CLOSED.0.lock().unwrap() = Some(code);
        CLOSED.1.notify_all();
    });
}

fn wait_closed() -> i32 {
    let mut g = CLOSED.0.lock().unwrap();
    loop {
        if let Some(c) = *g {
            return c;
        }
        g = CLOSED.1.wait(g).unwrap();
    }
}

fn wait_for_signal(rfd: libc::c_int) {
    unsafe {
        let mut b = 0u8;
        loop {
            let n = libc::read(rfd, &mut b as *mut u8 as *mut libc::c_void, 1);
            if n >= 1 {
                break;
            }
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
    }
}

/// Go `utils.MakeAddress`.
fn make_address(ks: &KeyStore, account: &str) -> Result<quorum_accounts::Account, String> {
    // If the specified account is a valid address, return it
    if quorum_common::is_hex_address(account) {
        return Ok(quorum_accounts::Account { address: quorum_common::Address::from_hex(account), url: Default::default() });
    }
    // Otherwise try to interpret the account as a keystore index
    let index = match account.parse::<i64>() {
        Ok(i) if i >= 0 => i as usize,
        _ => return Err(format!("invalid account address or index {}", quorum_common::math::go_quote(account))),
    };
    log::warn!("-------------------------------------------------------------------");
    log::warn!("Referring to accounts by order in the keystore folder is dangerous!");
    log::warn!("This functionality is deprecated and will be removed in the future!");
    log::warn!("Please use explicit addresses! (can search via `geth account list`)");
    log::warn!("-------------------------------------------------------------------");
    let accs = ks.accounts();
    if accs.len() <= index {
        return Err(format!("index {} higher than number of accounts {}", index, accs.len()));
    }
    Ok(accs[index].clone())
}

/// Go `unlockAccount`: tries unlocking the specified account a few times (3 prompts at most).
fn unlock_account(ks: &KeyStore, address: &str, i: usize, passwords: &[String]) -> (quorum_accounts::Account, String) {
    let account = make_address(ks, address).unwrap_or_else(|e| fatal(format!("Could not list accounts: {e}")));
    let mut err = None;
    for trials in 0..3 {
        let prompt = format!("Unlocking account {} | Attempt {}/{}", address, trials + 1, 3);
        let password = crate::prompt::get_pass_phrase_with_list(&prompt, false, i, passwords);
        match ks.unlock(&account, &password) {
            Ok(()) => {
                log::info!("Unlocked account address={}", account.address.hex());
                return (account, password);
            }
            Err(quorum_accounts::Error::AmbiguousAddr(_)) => {
                log::info!("Unlocked account address={}", account.address.hex());
                return (ambiguous_addr_recovery(ks, &account.address, &password), password);
            }
            Err(quorum_accounts::Error::Decrypt) => err = Some(quorum_accounts::Error::Decrypt),
            Err(e) => {
                // No need to prompt again if the error is not decryption-related.
                err = Some(e);
                break;
            }
        }
    }
    // All trials expended to unlock account, bail out
    fatal(format!("Failed to unlock account {} ({})", address, err.expect("a failed trial")))
}

/// Go `ambiguousAddrRecovery`.
fn ambiguous_addr_recovery(ks: &KeyStore, addr: &quorum_common::Address, auth: &str) -> quorum_accounts::Account {
    let matches: Vec<_> = ks.accounts().into_iter().filter(|a| a.address == *addr).collect();
    println!("Multiple key files exist for address {}:", hex::encode(addr.as_bytes()));
    for a in &matches {
        println!("   {}", a.url);
    }
    println!("Testing your password against all of them...");
    let matched = matches.iter().find(|a| ks.unlock(a, auth).is_ok()).cloned().unwrap_or_else(|| fatal("None of the listed files could be unlocked."));
    println!("Your password unlocked {}", matched.url);
    println!("In order to avoid this warning, you need to remove the following duplicate key files:");
    for a in &matches {
        if *a != matched {
            println!("   {}", a.url);
        }
    }
    matched
}

/// Go `unlockAccounts`.
fn unlock_accounts(node: &quorum_node::Node, f: &Flags, list: &str) {
    // If insecure account unlocking is not allowed and the node's APIs are exposed to external: skip unlocking
    if list.split(',').all(|s| s.trim().is_empty()) {
        return;
    }
    if !node.config().insecure_unlock_allowed && node.config().ext_rpc_enabled() {
        fatal("Account unlock with HTTP access is forbidden!");
    }
    let kb = keystore_of(node);
    let passwords = crate::prompt::make_password_list(f);
    for (i, addr) in list.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).enumerate() {
        unlock_account(ks(&kb), addr, i, &passwords);
    }
}

