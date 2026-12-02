//! Port of `consensus/misc/forks.go`.

use crate::Error;
use quorum_common::Hash;
use quorum_params::ChainConfig;
use quorum_types::Header;

/// VerifyForkHashes verifies that blocks conforming to network hard-forks do have the correct
/// hashes, to avoid clients going off on different chains. This is an optional feature.
pub fn verify_fork_hashes(config: &ChainConfig, header: &Header, uncle: bool) -> Result<(), Error> {
    // We don't care about uncles
    if uncle {
        return Ok(());
    }
    // If the homestead reprice hash is set, validate it
    if let Some(b) = &config.eip150_block {
        if *b == header.number && config.eip150_hash != Hash::ZERO && config.eip150_hash != header.hash() {
            return Err(Error::msg(format!(
                "homestead gas reprice fork: have 0x{}, want 0x{}",
                hex_of(&header.hash()),
                hex_of(&config.eip150_hash)
            )));
        }
    }
    // All ok, return
    Ok(())
}

fn hex_of(h: &Hash) -> String {
    h.0.iter().map(|b| format!("{b:02x}")).collect()
}
