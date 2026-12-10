//! evm executes EVM code snippets: a port of GoQuorum's `cmd/evm` (urfave/cli v1 behaviour
//! included).

mod alloc;
mod cli;
mod runner;
mod staterunner;
mod t8n;

use cli::{flag, FlagDef, Flags, Kind};
use std::io::Write;

#[global_allocator]
static GLOBAL: alloc::Counting = alloc::Counting;

pub const VERSION_LINE: &str = "evm version 1.10.3-stable(quorum-v24.4.1)";

const ROOT_HELP: &str = include_str!("help/root.txt");
const HELP_HELP: &str = include_str!("help/help.txt");

/// Global flags (`app.Flags`).
pub const GLOBAL_FLAGS: &[FlagDef] = &[
    flag("bench", Kind::Bool),
    flag("create", Kind::Bool),
    flag("debug", Kind::Bool),
    flag("verbosity", Kind::Int),
    flag("code", Kind::Str),
    flag("codefile", Kind::Str),
    flag("gas", Kind::Uint64),
    flag("price", Kind::Big),
    flag("value", Kind::Big),
    flag("dump", Kind::Bool),
    flag("input", Kind::Str),
    flag("inputfile", Kind::Str),
    flag("memprofile", Kind::Str),
    flag("cpuprofile", Kind::Str),
    flag("statdump", Kind::Bool),
    flag("prestate", Kind::Str),
    flag("json", Kind::Bool),
    flag("sender", Kind::Str),
    flag("receiver", Kind::Str),
    flag("nomemory", Kind::Bool),
    flag("nostack", Kind::Bool),
    flag("nostorage", Kind::Bool),
    flag("noreturndata", Kind::Bool),
    flag("vm.evm", Kind::Str),
    // urfave's built-in flags
    flag("version", Kind::Bool),
    flag("v", Kind::Bool),
];

/// An error returned from a command: printed to stderr, exit code `code`.
#[derive(Debug)]
pub struct AppError {
    pub code: i32,
    pub msg: String,
}

impl AppError {
    pub fn new(msg: impl Into<String>) -> AppError {
        AppError { code: 1, msg: msg.into() }
    }
    pub fn numbered(code: i32, msg: impl Into<String>) -> AppError {
        AppError { code, msg: format!("ERROR({}): {}", code, msg.into()) }
    }
}

/// `fmt.Fprintln(os.Stderr, "Fatal: ..."); os.Exit(1)`
pub fn fatalf(msg: String) -> ! {
    // utils.Fatalf writes to stdout and stderr both (non-windows)
    println!("Fatal: {msg}");
    let _ = std::io::stdout().flush();
    eprintln!("Fatal: {msg}");
    std::process::exit(1);
}

/// Go style `open <path>: <reason>` error text.
pub fn go_io_err(op: &str, path: &str, e: &std::io::Error) -> String {
    let reason = match e.raw_os_error() {
        Some(2) => "no such file or directory".to_string(),
        Some(13) => "permission denied".to_string(),
        Some(21) => return format!("read {path}: is a directory"),
        Some(20) => "not a directory".to_string(),
        _ => {
            let s = e.to_string();
            // strip Rust's " (os error N)" suffix and lower-case like strerror
            let s = s.split(" (os error").next().unwrap_or("").to_string();
            let mut c = s.chars();
            match c.next() {
                Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
                None => s,
            }
        }
    };
    format!("{op} {path}: {reason}")
}

/// `ioutil.ReadFile`
pub fn read_file(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| go_io_err("open", path, &e))
}

pub struct Ctx {
    pub global: Flags,
    pub args: Vec<String>,
}

impl Ctx {
    pub fn first(&self) -> &str {
        self.args.first().map(|s| s.as_str()).unwrap_or("")
    }
}

fn command_help(name: &str) -> Option<&'static str> {
    Some(match name {
        "compile" => include_str!("help/compile.txt"),
        "disasm" => include_str!("help/disasm.txt"),
        "run" => include_str!("help/run.txt"),
        "statetest" => include_str!("help/statetest.txt"),
        "transition" | "t8n" => include_str!("help/transition.txt"),
        "help" => HELP_HELP,
        _ => return None,
    })
}

fn out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

fn run_app(argv: &[String]) -> Result<(), AppError> {
    let mut global = Flags::default();
    let mut help = false;
    let rest = match cli::parse(&argv[1.min(argv.len())..], GLOBAL_FLAGS, &mut global, &mut help) {
        Ok(r) => r,
        Err(e) => {
            out(&format!("Incorrect Usage. {e}\n\n{ROOT_HELP}"));
            return Err(AppError::new(e));
        }
    };
    cli::normalize_numbers(GLOBAL_FLAGS, &mut global);
    if help {
        out(ROOT_HELP);
        return Ok(());
    }
    if global.bool("version") || global.bool("v") {
        out(&format!("{VERSION_LINE}\n"));
        return Ok(());
    }
    let name = match rest.first() {
        Some(n) => n.as_str(),
        None => {
            out(ROOT_HELP);
            return Ok(());
        }
    };
    let cmd_args = &rest[1..];
    match name {
        "help" | "h" => {
            return match cmd_args.first() {
                None => {
                    out(ROOT_HELP);
                    Ok(())
                }
                Some(c) => match command_help(c) {
                    Some(h) => {
                        out(h);
                        Ok(())
                    }
                    None => Err(AppError { code: 3, msg: format!("No help topic for '{c}'") }),
                },
            };
        }
        "compile" | "disasm" | "run" | "statetest" | "transition" | "t8n" => {}
        _ => return Err(AppError { code: 3, msg: format!("No help topic for '{name}'") }),
    }
    // command-level flags (only transition has any); flags may follow positional arguments
    let canonical = if name == "t8n" { "transition" } else { name };
    let defs: &[FlagDef] = if canonical == "transition" { t8n::FLAGS } else { &[] };
    let mut cflags = Flags::default();
    let mut chelp = false;
    let reordered = cli::reorder_args(cmd_args);
    let positional = match cli::parse(&reordered, defs, &mut cflags, &mut chelp) {
        Ok(p) => p,
        Err(e) => {
            out(&format!("Incorrect Usage: {e}\n\n{}", command_help(canonical).unwrap()));
            return Err(AppError::new(e));
        }
    };
    cli::normalize_numbers(defs, &mut cflags);
    if chelp {
        out(command_help(canonical).unwrap());
        return Ok(());
    }
    let ctx = Ctx { global, args: positional };
    match canonical {
        "compile" => runner::compile_cmd(&ctx),
        "disasm" => runner::disasm_cmd(&ctx),
        "run" => runner::run_cmd(&ctx),
        "statetest" => staterunner::state_test_cmd(&ctx),
        "transition" => t8n::main(&ctx, &cflags),
        _ => unreachable!(),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    // Deep EVM recursion needs more than the default 8 MiB main-thread stack in debug builds;
    // run on a big-stack thread (virtual memory only, untouched pages cost nothing).
    let h = std::thread::Builder::new().stack_size(256 << 20).spawn(move || run_app(&argv)).expect("spawn");
    let res = h.join().unwrap_or_else(|_| std::process::exit(2));
    if let Err(e) = res {
        let _ = std::io::stdout().flush();
        eprintln!("{}", e.msg);
        std::process::exit(e.code);
    }
}
