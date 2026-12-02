#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let cli = match quorum_geth::cli_parse::parse_args(std::env::args().collect()) {
        Ok(cli) => cli,
        // urfave/cli: unknown flag, bad value, missing value or unknown command exit 1 where clap exits 2
        Err(exit) => exit.exit(),
    };
    std::process::exit(quorum_geth::run::run(cli));
}
