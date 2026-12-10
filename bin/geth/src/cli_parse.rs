//! The command line grammar of urfave/cli v1 as `cmd/geth` uses it.
//!
//! In Go the app declares the global flags (`app.Flags`) and every command declares the flags of
//! its own (`Command.Flags`); the command's flags are parsed after the command name. Every command
//! action is wrapped in `utils.MigrateFlags`, which copies each flag that was set after the command
//! into the global flag set (`ctx.GlobalSet`), so that
//!
//! * a global flag before the command applies, whether or not the command declares it;
//! * a flag the command declares applies after the command, and wins over the same flag before it
//!   (the later one wins, as with a flag given twice);
//! * a flag the command does not declare is an error after the command, where the global flag of the
//!   same name is fine before it: `flag provided but not defined: -name` on stderr, `Incorrect
//!   Usage: flag provided but not defined: -name` and the usage of the command on stdout, exit 1
//!   (`Incorrect Usage.` with a dot when the flag stands before the command or before the
//!   sub-command of `account`);
//! * positional arguments in front of the first flag are moved behind the flags (`SkipArgReorder`
//!   is false, see `reorder`); the parsing of flags ends at the first positional argument after it;
//! * `-flag` and `--flag` are the same, and a flag given twice takes the last value.
//!
//! The table of the flags every command declares is [`declared`]; `tests/cli_matrix.py` compares
//! this grammar with the Go binary command by command (115 cases, all equal), and the second part
//! of `acceptance/profile/flagclass.sh` does so on the images.
//!
//! # Per command (Go `cmd/geth`, urfave/cli v1.20)
//!
//! | command | flags accepted after it | a global flag before it | undeclared flag after it |
//! |---|---|---|---|
//! | `init <genesis>` | `datadir` | applies (also the ones it does not declare) | stderr `flag provided but not defined: -f`, stdout `Incorrect Usage: ...` and its usage, exit 1 |
//! | `account list` | `datadir`, `keystore` | applies | same |
//! | `account new` | `datadir`, `keystore`, `password`, `lightkdf` | applies | same |
//! | `account import <key>` | `datadir`, `keystore`, `password`, `lightkdf` | applies | same |
//! | `import <files>` | `datadir`, `syncmode`, `gcmode`, `txlookuplimit`, `cache`, `cache.database`, `cache.gc`, `snapshot`, `metrics`, `metrics.expensive`, `metrics.addr`, `metrics.port`, `metrics.influxdb`, `metrics.influxdb.{endpoint,database,username,password,tags}` | applies | same |
//! | `export <file> [first last]` | `datadir`, `cache`, `syncmode` | applies | same |
//! | `removedb` | `datadir` | applies | same |
//! | `version` | none | applies (ignored) | same |
//! | `dumpconfig` | all node and rpc flags (every app flag but the debug, metrics, console and logging ones) | applies | same |
//! | `account` (before its sub-command) | none | applies | `Incorrect Usage.` (with a dot) and the usage of `account`, exit 1 |
//! | none (before the command) | every flag of the app | | `Incorrect Usage.` (with a dot) and the app usage, exit 1 |
//!
//! Other lines of the table, each checked against the Go binary:
//!
//! * the same flag before and after the command: the one after the command wins (`MigrateFlags`);
//! * a flag that needs a value and has none: `flag needs an argument: -name`, stdout
//!   `Incorrect Usage: ...`, exit 1;
//! * `account foo`: `No help topic for 'foo'` on stderr, exit 3; an unknown command: `invalid
//!   command: "foo"`, exit 1; `version extra` and `removedb extra` ignore the argument;
//! * `export out.rlp --datadir d 1 3`: Go parses `--datadir d` and stops at the `1`, and what comes
//!   after is positional, in front of what stood before the first flag (`reorder`), so the file is
//!   `1` and Go fails with `block number not an integer`; `import --datadir d f.rlp --cache 256`
//!   imports the files `f.rlp`, `--cache` and `256`;
//! * `import` logs the error of a file (`Import error`), goes on with the next file, prints `Import
//!   done in ...` and leaves with exit 1 and the error on stderr; `import` and `export` on a datadir
//!   without a genesis block are `Fatal: No existing genesis`;
//! * `account new` makes no node (nothing but the key under the key directory is written);
//! * `removedb` reads one answer per database from stdin and `Fatal: EOF` at the end of it; what the
//!   `y` answers deleted stays deleted (the matrix compares the files left for "", "y\ny\n", "n",
//!   "y\nn\n");
//! * `fatal` writes `Fatal: ...` to stdout and stderr (once when they are the same file), exit 1.
//!
//! Known differences (cosmetic): the message for a flag value that does not parse (Go: `invalid
//! value "abc" for flag -networkid: parse error` after `Incorrect Usage.`, here clap's text; the
//! exit code is the same, 1), the usage text printed after `Incorrect Usage` (this port prints one
//! line, Go the flag list), `--help` of a command, and the commands and flags in
//! [`UNPORTED_COMMANDS`] / [`UNPORTED_FLAGS`], which are refused with `... not supported by this port`.

use std::collections::HashMap;

use clap::{Args, CommandFactory, Parser};

use crate::flags::{AccountCmd, Cli, Command, Flags};

/// What to print and how to leave when the command line is not valid (or only asks for help).
#[derive(Debug)]
pub struct Exit {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Exit {
    fn err(msg: impl Into<String>) -> Exit {
        Exit { code: 1, stdout: String::new(), stderr: format!("{}\n", msg.into()) }
    }

    /// urfave/cli `ShowAppHelp` / `ShowCommandHelp` after `flag provided but not defined`.
    /// `name` is the flag, or the flag after a NUL (see `scan`) when it lacks its value.
    fn undefined(name: &str, usage: &str, dot: bool) -> Exit {
        let msg = match name.strip_prefix('\0') {
            Some(n) => format!("flag needs an argument: -{n}"),
            None => format!("flag provided but not defined: -{name}"),
        };
        let sep = if dot { "." } else { ":" };
        Exit { code: 1, stdout: format!("Incorrect Usage{sep} {msg}\n\nUSAGE:\n   {usage}\n"), stderr: format!("{msg}\n") }
    }

    /// Prints and leaves the process.
    pub fn exit(self) -> ! {
        use std::io::Write;
        let _ = std::io::stdout().write_all(self.stdout.as_bytes());
        let _ = std::io::stderr().write_all(self.stderr.as_bytes());
        let _ = std::io::stdout().flush();
        std::process::exit(self.code)
    }
}

/// The commands of the Go binary this port does not have.
const UNPORTED_COMMANDS: &[&str] = &[
    "attach", "console", "db", "dump", "dumpgenesis", "export-preimages", "import-preimages", "js", "license", "makecache", "makedag", "mpsdbupgrade", "show-deprecated-flags", "snapshot",
    "version-check",
];

/// Global flags of the Go binary (`app.Flags`) that this port does not have.
const UNPORTED_FLAGS: &[&str] = &[
    "authorizationlist", "bloomfilter.size", "catalyst", "datadir.minfreedisk", "dev", "dev.period", "discovery.dns", "ethash.cachedir", "ethash.cachesinmem",
    "ethash.cacheslockmmap", "ethash.cachesondisk", "ethash.dagdir", "ethash.dagsinmem", "ethash.dagslockmmap", "ethash.dagsondisk", "ethstats", "exec", "fakepow", "goerli",
    "graphql", "graphql.corsdomain", "graphql.vhosts", "jspath", "light.egress", "light.ingress", "light.maxpeers", "light.nopruning", "light.nosyncserve", "light.serve",
    "log.backtrace", "log.debug", "log.json", "mainnet", "miner.notify", "miner.notify.full", "nocompaction", "override.berlin", "pcscdpath", "plugins",
    "plugins.localverify", "plugins.publickey", "plugins.skipverify", "preload", "rinkeby", "ropsten", "rpc", "rpcaddr",
    "rpcapi", "rpcclitls.cacert", "rpcclitls.cert", "rpcclitls.ciphersuites", "rpcclitls.insecureskipverify", "rpcclitoken", "rpccorsdomain", "rpcport", "rpcvhosts",
    "signer", "ulc.fraction", "ulc.onlyannounce", "ulc.servers", "vm.evm", "vm.ewasm", "vmdebug", "yolov3"
];

/// Spellings this port parses but the Go binary does not define: `flag provided but not defined`.
const NOT_IN_GO: &[&str] = &["blockprofilerate", "cpuprofile", "memprofilerate", "pprofaddr", "pprofport"];

/// The global flags `dumpconfig` does not declare (`dumpConfigCommand.Flags = nodeFlags + rpcFlags`;
/// the debug (pprof, trace, verbosity, vmodule), metrics, console and logging flags are not in it).
const NOT_IN_DUMPCONFIG: &[&str] = &[
    "exec", "help", "jspath", "log.backtrace", "log.debug", "log.json", "metrics", "metrics.addr", "metrics.expensive", "metrics.influxdb", "metrics.influxdb.database",
    "metrics.influxdb.endpoint", "metrics.influxdb.password", "metrics.influxdb.tags", "metrics.influxdb.username", "metrics.port", "pprof", "pprof.addr", "pprof.blockprofilerate",
    "pprof.cpuprofile", "pprof.memprofilerate", "pprof.port", "preload", "rpcclitls.cacert", "rpcclitls.cert", "rpcclitls.ciphersuites", "rpcclitls.insecureskipverify", "rpcclitoken", "trace",
    "verbosity", "vmodule",
];

const IMPORT_FLAGS: &[&str] = &[
    "datadir", "syncmode", "gcmode", "txlookuplimit", "cache", "cache.database", "cache.gc", "snapshot", "metrics", "metrics.expensive", "metrics.addr", "metrics.port", "metrics.influxdb",
    "metrics.influxdb.endpoint", "metrics.influxdb.database", "metrics.influxdb.username", "metrics.influxdb.password", "metrics.influxdb.tags",
];

/// A command or sub-command of the Go binary this port has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Init,
    AccountList,
    AccountNew,
    AccountUpdate,
    AccountImport,
    WalletImport,
    Import,
    Export,
    Version,
    Dumpconfig,
    Removedb,
}

impl Cmd {
    pub const ALL: [Cmd; 11] = [Cmd::Init, Cmd::AccountList, Cmd::AccountNew, Cmd::AccountUpdate, Cmd::AccountImport, Cmd::WalletImport, Cmd::Import, Cmd::Export, Cmd::Version, Cmd::Dumpconfig, Cmd::Removedb];

    pub fn name(self) -> &'static str {
        match self {
            Cmd::Init => "init",
            Cmd::AccountList => "account list",
            Cmd::AccountNew => "account new",
            Cmd::AccountUpdate => "account update",
            Cmd::AccountImport => "account import",
            Cmd::WalletImport => "wallet import",
            Cmd::Import => "import",
            Cmd::Export => "export",
            Cmd::Version => "version",
            Cmd::Dumpconfig => "dumpconfig",
            Cmd::Removedb => "removedb",
        }
    }

    fn usage(self) -> String {
        let args = match self {
            Cmd::Init => " <genesisPath>",
            Cmd::AccountImport | Cmd::WalletImport => " <keyFile>",
            Cmd::AccountUpdate => " <address>",
            Cmd::Import => " <filename> (<filename 2> ... <filename N>) ",
            Cmd::Export => " <filename> [<blockNumFirst> <blockNumLast>]",
            _ => "",
        };
        format!("{} [command options]{args}", self.name().rsplit(' ').next().unwrap())
    }
}

/// The flags the Go command declares (`Command.Flags`), by name. `dumpconfig` declares the flags
/// of the node (`nodeFlags + rpcFlags`): all the global flags but [`NOT_IN_DUMPCONFIG`], which
/// [`is_declared`] applies.
pub fn declared(cmd: Cmd) -> Vec<&'static str> {
    match cmd {
        Cmd::Init | Cmd::Removedb => vec!["datadir"],
        Cmd::AccountList => vec!["datadir", "keystore"],
        Cmd::AccountNew | Cmd::AccountImport | Cmd::WalletImport => vec!["datadir", "keystore", "password", "lightkdf"],
        Cmd::AccountUpdate => vec!["datadir", "keystore", "lightkdf"],
        Cmd::Import => IMPORT_FLAGS.to_vec(),
        Cmd::Export => vec!["datadir", "cache", "syncmode"],
        Cmd::Version => vec![],
        Cmd::Dumpconfig => vec![],
    }
}

fn is_declared(cmd: Cmd, name: &str, meta: &Meta) -> bool {
    if cmd == Cmd::Dumpconfig {
        return !NOT_IN_DUMPCONFIG.contains(&name) && !NOT_IN_GO.contains(&name) && (meta.takes.contains_key(name) || UNPORTED_FLAGS.contains(&name));
    }
    declared(cmd).contains(&name)
}

/// The flags of [`Flags`]: the name and whether the flag takes the next argument as its value.
struct Meta {
    takes: HashMap<String, bool>,
}

impl Meta {
    fn new() -> Meta {
        let c = Flags::augment_args(clap::Command::new("geth"));
        let mut takes = HashMap::new();
        for a in c.get_arguments() {
            if let Some(l) = a.get_long() {
                takes.insert(l.to_string(), a.get_action().takes_values() && !a.is_require_equals_set());
            }
        }
        Meta { takes }
    }

    /// The flag exists in Go's app (and, if `NOT_IN_GO`, not).
    fn go_knows(&self, name: &str) -> bool {
        !NOT_IN_GO.contains(&name) && (self.takes.contains_key(name) || UNPORTED_FLAGS.contains(&name))
    }
}

struct Scan {
    /// the flags as `--name` / `--name=value` / `--name`, `value` tokens
    flags: Vec<String>,
    positionals: Vec<String>,
    help: bool,
}

/// Splits tokens into flags and positionals, as Go's `flag` package does (a flag takes the next
/// argument as its value unless it is a bool or has `=value`). `accept` decides whether a name is
/// declared; the first one that is not ends the scan with that name (a value-taking flag at the end
/// of the arguments ends it with its name behind a NUL).
fn scan(tokens: &[String], meta: &Meta, accept: &dyn Fn(&str) -> bool, stop_at_positional: bool) -> Result<Scan, String> {
    let mut s = Scan { flags: Vec::new(), positionals: Vec::new(), help: false };
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        i += 1;
        if t == "--" {
            s.positionals.extend(tokens[i..].iter().cloned());
            break;
        }
        if t.len() > 1 && t.starts_with('-') {
            let body = t.trim_start_matches('-');
            let (name, value) = match body.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (body, None),
            };
            if name == "help" || name == "h" {
                s.help = true;
                continue;
            }
            if !accept(name) {
                return Err(name.to_string());
            }
            match value {
                Some(v) => s.flags.push(format!("--{name}={v}")),
                None => {
                    s.flags.push(format!("--{name}"));
                    if meta.takes.get(name).copied().unwrap_or(false) {
                        if i >= tokens.len() {
                            // Go: `flag needs an argument: -name`; the error carries the name behind a NUL
                            return Err(format!("\0{name}"));
                        }
                        s.flags.push(tokens[i].clone());
                        i += 1;
                    }
                }
            }
        } else {
            s.positionals.push(t.clone());
            if stop_at_positional {
                s.positionals.extend(tokens[i..].iter().cloned());
                break;
            }
        }
    }
    Ok(s)
}

/// The argument "reordering" of urfave/cli v1.20 (`Command.Run`, `SkipArgReorder` false): everything
/// from the first argument that starts with `-` (and is not a lone `-`) up to a `--` is parsed
/// first, then the arguments that came before that flag and the ones from the `--` on. Go's `flag`
/// package stops at the first argument that is not a flag, so a positional argument that follows
/// a flag ends the parsing: what comes after it is positional too, flags included, and it comes
/// before the arguments that stood in front of the first flag (`export out.rlp --datadir d 1 3`
/// is `export 1 3 out.rlp`).
fn reorder(tokens: &[String]) -> Vec<String> {
    let mut first_flag = None;
    let mut terminator = None;
    for (i, a) in tokens.iter().enumerate() {
        if a == "--" {
            terminator = Some(i);
            break;
        } else if a == "-" {
            continue;
        } else if a.starts_with('-') && first_flag.is_none() {
            first_flag = Some(i);
        }
    }
    let Some(f) = first_flag else { return tokens.to_vec() };
    let mut regular: Vec<String> = tokens[..f].to_vec();
    let flag_args: Vec<String> = match terminator {
        Some(t) => {
            regular.extend(tokens[t..].iter().cloned());
            tokens[f..t].to_vec()
        }
        None => tokens[f..].to_vec(),
    };
    let mut all = flag_args;
    all.extend(regular);
    all
}

/// The app level: every flag of the Go app is accepted before the command; the ones this port has
/// not are named as such.
fn app_error(name: &str, meta: &Meta) -> Exit {
    if meta.go_knows(name) {
        Exit::err(format!("flag provided but not supported by this port: -{name}"))
    } else {
        Exit::undefined(name, "geth [options] [command] [command options] [arguments...]", true)
    }
}

fn unported(name: &str, meta: &Meta) -> Option<Exit> {
    if !meta.takes.contains_key(name) && meta.go_knows(name) {
        return Some(Exit::err(format!("flag provided but not supported by this port: -{name}")));
    }
    None
}

/// Parses the command line (`args[0]` is the program).
pub fn parse_args(args: Vec<String>) -> Result<Cli, Exit> {
    let meta = Meta::new();
    let argv0 = args.first().cloned().unwrap_or_else(|| "geth".to_string());
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let known = |n: &str| meta.go_knows(n);
    // the app level: flags up to the first positional, which is the command
    let pre = scan(&rest, &meta, &known, true).map_err(|n| app_error(&n, &meta))?;
    let help_top = |args: Vec<String>| -> Exit {
        match Cli::try_parse_from(args) {
            Err(e) => Exit { code: if e.use_stderr() { 1 } else { 0 }, stdout: if e.use_stderr() { String::new() } else { e.to_string() }, stderr: if e.use_stderr() { e.to_string() } else { String::new() } },
            Ok(_) => Exit { code: 0, stdout: String::new(), stderr: String::new() },
        }
    };
    for f in pre.flags.iter().filter(|f| f.starts_with("--")) {
        let name = f.trim_start_matches('-').split('=').next().unwrap_or("");
        if let Some(e) = unported(name, &meta) {
            return Err(e);
        }
    }
    let mut tokens: Vec<String> = pre.flags.clone();
    let (command, post) = match pre.positionals.split_first() {
        None => {
            if pre.help {
                return Err(help_top(vec![argv0, "--help".to_string()]));
            }
            (None, Vec::new())
        }
        Some((c, post)) => (Some(c.clone()), post.to_vec()),
    };
    let mut cli_command = None;
    if let Some(name) = command {
        if pre.help {
            return Err(help_top(vec![argv0, "--help".to_string()]));
        }
        let cmd = match name.as_str() {
            "init" => Some(Cmd::Init),
            "import" => Some(Cmd::Import),
            "export" => Some(Cmd::Export),
            "version" => Some(Cmd::Version),
            "dumpconfig" => Some(Cmd::Dumpconfig),
            "removedb" => Some(Cmd::Removedb),
            "account" | "wallet" => None,
            "help" | "h" => return Err(help_top(vec![argv0, "--help".to_string()])),
            n if UNPORTED_COMMANDS.contains(&n) => return Err(Exit::err(format!("command not supported by this port: {n}"))),
            n => return Err(Exit::err(format!("invalid command: {n:?}"))),
        };
        let (cmd, post) = match cmd {
            Some(c) => (c, post),
            None => {
                // `account` and `wallet` declare no flag of their own: the first argument is the sub-command
                let wallet = name == "wallet";
                let parent = if wallet { "wallet" } else { "account" };
                let s = scan(&post, &meta, &|_| false, true).map_err(|n| Exit::undefined(&n, &format!("geth {parent} command [command options] [arguments...]"), true))?;
                if s.help || s.positionals.is_empty() {
                    let text = if wallet {
                        "NAME:\n   geth wallet - \n    geth wallet import /path/to/my/presale.wallet\n\nwill prompt for your password and imports your ether presale account.\nIt can be used non-interactively with the --password option taking a\npasswordfile as argument containing the wallet password in plaintext.\n\nUSAGE:\n   geth wallet command [command options] [arguments...]\n\nCOMMANDS:\n   ACCOUNT COMMANDS:\n     import  Import Ethereum presale wallet\n"
                    } else {
                        "NAME:\n   geth account - Manage accounts\n\nUSAGE:\n   geth account command [command options] [arguments...]\n\nCOMMANDS:\n   list    Print summary of existing accounts\n   new     Create a new account\n   update  Update an existing account\n   import  Import a private key into a new account\n"
                    };
                    return Err(Exit { code: 0, stdout: text.to_string(), stderr: String::new() });
                }
                let sub = match (wallet, s.positionals[0].as_str()) {
                    (false, "list") => Cmd::AccountList,
                    (false, "new") => Cmd::AccountNew,
                    (false, "import") => Cmd::AccountImport,
                    (false, "update") => Cmd::AccountUpdate,
                    (true, "import") => Cmd::WalletImport,
                    (_, other) => return Err(Exit { code: 3, stdout: String::new(), stderr: format!("No help topic for '{other}'\n") }),
                };
                (sub, s.positionals[1..].to_vec())
            }
        };
        let accept = |n: &str| is_declared(cmd, n, &meta);
        let s = scan(&reorder(&post), &meta, &accept, true).map_err(|n| Exit::undefined(&n, &cmd.usage(), false))?;
        if s.help {
            return Err(Exit { code: 0, stdout: format!("{}\n", cmd.usage()), stderr: String::new() });
        }
        for f in s.flags.iter().filter(|f| f.starts_with("--")) {
            let name = f.trim_start_matches('-').split('=').next().unwrap_or("");
            if let Some(e) = unported(name, &meta) {
                return Err(e);
            }
        }
        // MigrateFlags: what is set after the command replaces what was set before it
        tokens.extend(s.flags);
        let p = s.positionals;
        cli_command = Some(match cmd {
            Cmd::Init => Command::Init { args: p },
            Cmd::AccountList => Command::Account { cmd: AccountCmd::List },
            Cmd::AccountNew => Command::Account { cmd: AccountCmd::New },
            Cmd::AccountImport => Command::Account { cmd: AccountCmd::Import { args: p } },
            Cmd::AccountUpdate => Command::Account { cmd: AccountCmd::Update { args: p } },
            Cmd::WalletImport => Command::Account { cmd: AccountCmd::WalletImport { args: p } },
            Cmd::Import => Command::Import { args: p },
            Cmd::Export => Command::Export { args: p },
            Cmd::Version => Command::Version,
            Cmd::Dumpconfig => Command::Dumpconfig { args: p },
            Cmd::Removedb => Command::Removedb,
        });
    }
    let mut full = vec![argv0];
    full.extend(tokens);
    match Cli::try_parse_from(full) {
        Ok(mut cli) => {
            cli.command = cli_command;
            Ok(cli)
        }
        Err(e) => Err(Exit { code: if e.use_stderr() { 1 } else { 0 }, stdout: if e.use_stderr() { String::new() } else { e.to_string() }, stderr: if e.use_stderr() { e.to_string() } else { String::new() } }),
    }
}

/// Keeps `CommandFactory` linked for the help of the top level.
#[allow(dead_code)]
fn _top_help() -> clap::Command {
    Cli::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// urfave/cli v1.20 `Command.Run`: the arguments from the first flag on are parsed first, and
    /// the flag parsing ends at the first positional argument after it.
    #[test]
    fn reorder_follows_urfave_v1_20() {
        assert_eq!(reorder(&v(&["out.rlp", "--datadir", "d", "1", "3"])), v(&["--datadir", "d", "1", "3", "out.rlp"]));
        assert_eq!(reorder(&v(&["a", "--x", "b", "--", "c"])), v(&["--x", "b", "a", "--", "c"]));
        assert_eq!(reorder(&v(&["a", "-", "b"])), v(&["a", "-", "b"]));
        assert_eq!(reorder(&v(&["a", "b"])), v(&["a", "b"]));
    }

    #[test]
    fn export_arguments_after_a_flag_value_are_positional() {
        let cli = parse_args(v(&["geth", "export", "out.rlp", "--datadir", "d", "1", "3"])).unwrap();
        // Go sees `1 3 out.rlp`: the file is `1`, so the "range" is not a number
        match cli.command {
            Some(Command::Export { args }) => assert_eq!(args, v(&["1", "3", "out.rlp"])),
            other => panic!("{other:?}"),
        }
        // a flag after the first positional is a positional too (no "undeclared flag" error)
        let cli = parse_args(v(&["geth", "init", "--datadir", "d", "g.json", "--lightkdf"])).unwrap();
        match cli.command {
            Some(Command::Init { args }) => assert_eq!(args, v(&["g.json", "--lightkdf"])),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn undeclared_and_valueless_flags_after_a_command() {
        let e = parse_args(v(&["geth", "removedb", "--lightkdf"])).unwrap_err();
        assert_eq!((e.code, e.stderr.as_str()), (1, "flag provided but not defined: -lightkdf\n"));
        assert!(e.stdout.starts_with("Incorrect Usage: flag provided but not defined: -lightkdf"));
        let e = parse_args(v(&["geth", "removedb", "--datadir"])).unwrap_err();
        assert_eq!(e.stderr, "flag needs an argument: -datadir\n");
        let e = parse_args(v(&["geth", "--datadir"])).unwrap_err();
        assert!(e.stdout.starts_with("Incorrect Usage. flag needs an argument: -datadir"));
    }
}
