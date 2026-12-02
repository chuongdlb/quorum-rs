#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::Parser;

fn main() {
    let args = quorum_geth::flags::normalize_args(std::env::args());
    let cli = match quorum_geth::flags::Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            // `--help` prints on stdout and exits 0. Any other parse error (urfave/cli: unknown flag,
            // bad value, missing value, unknown command) exits 1 where clap exits 2.
            let code = if e.use_stderr() { 1 } else { 0 };
            let _ = e.print();
            std::process::exit(code);
        }
    };
    std::process::exit(quorum_geth::run::run(cli));
}
