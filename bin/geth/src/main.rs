#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::Parser;

fn main() {
    let args = quorum_geth::flags::normalize_args(std::env::args());
    let cli = quorum_geth::flags::Cli::parse_from(args);
    std::process::exit(quorum_geth::run::run(cli));
}
