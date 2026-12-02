//! Port of `core/forkid/forkid.go`: EIP-2124 fork identifiers.

use crate::blockchain::BlockChain;
use quorum_common::Hash;
use quorum_params::ChainConfig;
use quorum_rlp::{encode_list, Encodable};
use quorum_types::{Block, Header};
use std::fmt;
use std::sync::Arc;

/// Errors returned by the fork id [`Filter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// ErrRemoteStale is returned by the validator if a remote fork checksum is a subset of our
    /// already applied forks, but the announced next fork block is not on our already passed
    /// chain.
    RemoteStale,
    /// ErrLocalIncompatibleOrStale is returned by the validator if a remote fork checksum does
    /// not match any local checksum variation, signalling that the two chains have diverged in
    /// the past at some point (possibly at genesis).
    LocalIncompatibleOrStale,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::RemoteStale => f.write_str("remote needs update"),
            Error::LocalIncompatibleOrStale => f.write_str("local incompatible or needs update"),
        }
    }
}

impl std::error::Error for Error {}

/// Blockchain defines all necessary method to build a forkID.
pub trait Blockchain {
    /// Config retrieves the chain's fork configuration.
    fn config(&self) -> Arc<ChainConfig>;

    /// Genesis retrieves the chain's genesis block.
    fn genesis(&self) -> Arc<Block>;

    /// CurrentHeader retrieves the current head header of the canonical chain.
    fn current_header(&self) -> Arc<Header>;
}

impl Blockchain for BlockChain {
    fn config(&self) -> Arc<ChainConfig> {
        BlockChain::config(self).clone()
    }

    fn genesis(&self) -> Arc<Block> {
        BlockChain::genesis(self)
    }

    fn current_header(&self) -> Arc<Header> {
        BlockChain::current_header(self)
    }
}

/// ID is a fork identifier as defined by EIP-2124.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ID {
    /// CRC32 checksum of the genesis block and passed fork block numbers
    pub hash: [u8; 4],
    /// Block number of the next upcoming fork, or 0 if no forks are known
    pub next: u64,
}

impl Encodable for ID {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.hash.rlp_append(o);
            self.next.rlp_append(o);
        });
    }
}

/// Filter is a fork id filter to validate a remotely advertised ID.
pub type Filter = Box<dyn Fn(ID) -> Result<(), Error> + Send + Sync>;

/// NewID calculates the Ethereum fork ID from the chain config, genesis hash, and head.
pub fn new_id(config: &ChainConfig, genesis: &Hash, head: u64) -> ID {
    // Calculate the starting checksum from the genesis hash
    let mut hash = crc32_ieee(&genesis.0);

    // Calculate the current fork checksum and the next fork block
    let mut next = 0;
    for fork in gather_forks(config) {
        if fork <= head {
            // Fork already passed, checksum the previous hash and the fork number
            hash = checksum_update(hash, fork);
            continue;
        }
        next = fork;
        break;
    }
    ID { hash: checksum_to_bytes(hash), next }
}

/// NewIDWithChain calculates the Ethereum fork ID from an existing chain instance.
pub fn new_id_with_chain(chain: &dyn Blockchain) -> ID {
    new_id(&chain.config(), &chain.genesis().hash(), chain.current_header().number.as_limbs()[0])
}

/// NewFilter creates a filter that returns if a fork ID should be rejected or not based on the
/// local chain's status.
pub fn new_filter(chain: Arc<dyn Blockchain + Send + Sync>) -> Filter {
    let c2 = chain.clone();
    new_filter_fn(&chain.config(), &chain.genesis().hash(), move || c2.current_header().number.as_limbs()[0])
}

/// NewStaticFilter creates a filter at block zero.
pub fn new_static_filter(config: &ChainConfig, genesis: &Hash) -> Filter {
    new_filter_fn(config, genesis, || 0)
}

/// newFilter is the internal version of NewFilter, taking closures as its arguments instead of
/// a chain. The reason is to allow testing it without having to simulate an entire blockchain.
pub(crate) fn new_filter_fn(config: &ChainConfig, genesis: &Hash, headfn: impl Fn() -> u64 + Send + Sync + 'static) -> Filter {
    // Calculate the all the valid fork hash and fork next combos
    let mut forks = gather_forks(config);
    let mut sums: Vec<[u8; 4]> = Vec::with_capacity(forks.len() + 1); // 0th is the genesis
    let mut hash = crc32_ieee(&genesis.0);
    sums.push(checksum_to_bytes(hash));
    for fork in &forks {
        hash = checksum_update(hash, *fork);
        sums.push(checksum_to_bytes(hash));
    }
    // Add two sentries to simplify the fork checks and don't require special casing the last
    // one.
    forks.push(u64::MAX); // Last fork will never be passed

    // Create a validator that will filter out incompatible chains
    Box::new(move |id: ID| {
        // Run the fork checksum validation ruleset:
        //   1. If local and remote FORK_CSUM matches, compare local head to FORK_NEXT.
        //        The two nodes are in the same fork state currently. They might know
        //        of differing future forks, but that's not relevant until the fork
        //        triggers (might be postponed, nodes might be updated to match).
        //      1a. A remotely announced but remotely not passed block is already passed
        //          locally, disconnect, since the chains are incompatible.
        //      1b. No remotely announced fork; or not yet passed locally, connect.
        //   2. If the remote FORK_CSUM is a subset of the local past forks and the
        //      remote FORK_NEXT matches with the locally following fork block number,
        //      connect.
        //        Remote node is currently syncing. It might eventually diverge from
        //        us, but at this current point in time we don't have enough information.
        //   3. If the remote FORK_CSUM is a superset of the local past forks and can
        //      be completed with locally known future forks, connect.
        //        Local node is currently syncing. It might eventually diverge from
        //        the remote, but at this current point in time we don't have enough
        //        information.
        //   4. Reject in all other cases.
        let head = headfn();
        for (i, fork) in forks.iter().enumerate() {
            // If our head is beyond this fork, continue to the next (we have a dummy fork of
            // maxuint64 as the last item to always fail this check eventually).
            if head > *fork {
                continue;
            }
            // Found the first unpassed fork block, check if our current state matches the
            // remote checksum (rule #1).
            if sums[i] == id.hash {
                // Fork checksum matched, check if a remote future fork block already passed
                // locally without the local node being aware of it (rule #1a).
                if id.next > 0 && head >= id.next {
                    return Err(Error::LocalIncompatibleOrStale);
                }
                // Haven't passed locally a remote-only fork, accept the connection (rule #1b).
                return Ok(());
            }
            // The local and remote nodes are in different forks currently, check if the remote
            // checksum is a subset of our local forks (rule #2).
            for j in 0..i {
                if sums[j] == id.hash {
                    // Remote checksum is a subset, validate based on the announced next fork
                    if forks[j] != id.next {
                        return Err(Error::RemoteStale);
                    }
                    return Ok(());
                }
            }
            // Remote chain is not a subset of our local one, check if it's a superset by any
            // chance, signalling that we're simply out of sync (rule #3).
            for j in i + 1..sums.len() {
                if sums[j] == id.hash {
                    // Yay, remote checksum is a superset, ignore upcoming forks
                    return Ok(());
                }
            }
            // No exact, subset or superset match. We are on differing chains, reject.
            return Err(Error::LocalIncompatibleOrStale);
        }
        log::error!("Impossible fork ID validation id={:?}", id);
        Ok(()) // Something's very wrong, accept rather than reject
    })
}

/// IEEE CRC32 table (polynomial 0xedb88320).
const fn make_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static IEEE_TABLE: [u32; 256] = make_table();

/// Go `crc32.Update(crc, crc32.IEEETable, p)`.
fn crc32_update(crc: u32, p: &[u8]) -> u32 {
    let mut c = !crc;
    for b in p {
        c = IEEE_TABLE[((c as u8) ^ b) as usize] ^ (c >> 8);
    }
    !c
}

/// Go `crc32.ChecksumIEEE`.
fn crc32_ieee(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// checksumUpdate calculates the next IEEE CRC32 checksum based on the previous one and a fork
/// block number (equivalent to CRC32(original-blob || fork)).
fn checksum_update(hash: u32, fork: u64) -> u32 {
    crc32_update(hash, &fork.to_be_bytes())
}

/// checksumToBytes converts a uint32 checksum into a [4]byte array.
pub(crate) fn checksum_to_bytes(hash: u32) -> [u8; 4] {
    hash.to_be_bytes()
}

/// gatherForks gathers all the known forks and creates a sorted list out of them.
///
/// Go collects every `*big.Int` field of `ChainConfig` named `*Block` through reflection (minus
/// `QIP714Block`); the list below is that set of fields.
fn gather_forks(config: &ChainConfig) -> Vec<u64> {
    let rules = [
        &config.homestead_block,
        &config.dao_fork_block,
        &config.eip150_block,
        &config.eip155_block,
        &config.eip158_block,
        &config.byzantium_block,
        &config.constantinople_block,
        &config.petersburg_block,
        &config.istanbul_block,
        &config.muir_glacier_block,
        &config.berlin_block,
        &config.yolo_v3_block,
        &config.ewasm_block,
        &config.catalyst_block,
        // ignoring QIP714Block from fork check
        &config.max_code_size_change_block,
        &config.privacy_enhancements_block,
        &config.privacy_precompile_block,
        &config.enable_gas_price_block,
    ];
    // Gather all the fork block numbers
    let mut forks: Vec<u64> = rules.iter().filter_map(|r| r.as_ref().map(|b| b.as_limbs()[0])).collect();
    // Sort the fork block numbers to permit chronological XOR
    forks.sort_unstable();
    // Deduplicate block numbers applying multiple forks
    forks.dedup();
    // Skip any forks in block 0, that's the genesis ruleset
    if forks.first() == Some(&0) {
        forks.remove(0);
    }
    forks
}

#[cfg(test)]
mod tests {
    use super::*;
    use quorum_params::{GOERLI_CHAIN_CONFIG, GOERLI_GENESIS_HASH, MAINNET_CHAIN_CONFIG, MAINNET_GENESIS_HASH, RINKEBY_CHAIN_CONFIG, RINKEBY_GENESIS_HASH, ROPSTEN_CHAIN_CONFIG, ROPSTEN_GENESIS_HASH};

    fn id(h: u32, next: u64) -> ID {
        ID { hash: checksum_to_bytes(h), next }
    }

    /// TestCreation tests that different genesis and fork rule combinations result in the
    /// correct fork ID.
    #[test]
    fn test_creation() {
        let tests: Vec<(&ChainConfig, Hash, Vec<(u64, ID)>)> = vec![
            // Mainnet test cases
            (
                &MAINNET_CHAIN_CONFIG,
                *MAINNET_GENESIS_HASH,
                vec![
                    (0, id(0xfc64ec04, 1150000)),         // Unsynced
                    (1149999, id(0xfc64ec04, 1150000)),   // Last Frontier block
                    (1150000, id(0x97c2c34c, 1920000)),   // First Homestead block
                    (1919999, id(0x97c2c34c, 1920000)),   // Last Homestead block
                    (1920000, id(0x91d1f948, 2463000)),   // First DAO block
                    (2462999, id(0x91d1f948, 2463000)),   // Last DAO block
                    (2463000, id(0x7a64da13, 2675000)),   // First Tangerine block
                    (2674999, id(0x7a64da13, 2675000)),   // Last Tangerine block
                    (2675000, id(0x3edd5b10, 4370000)),   // First Spurious block
                    (4369999, id(0x3edd5b10, 4370000)),   // Last Spurious block
                    (4370000, id(0xa00bc324, 7280000)),   // First Byzantium block
                    (7279999, id(0xa00bc324, 7280000)),   // Last Byzantium block
                    (7280000, id(0x668db0af, 9069000)),   // First and last Constantinople, first Petersburg block
                    (9068999, id(0x668db0af, 9069000)),   // Last Petersburg block
                    (9069000, id(0x879d6e30, 9200000)),   // First Istanbul and first Muir Glacier block
                    (9199999, id(0x879d6e30, 9200000)),   // Last Istanbul and first Muir Glacier block
                    (9200000, id(0xe029e991, 12244000)),  // First Muir Glacier block
                    (12243999, id(0xe029e991, 12244000)), // Last Muir Glacier block
                    (12244000, id(0x0eb440f6, 0)),        // First Berlin block
                    (20000000, id(0x0eb440f6, 0)),        // Future Berlin block
                ],
            ),
            // Ropsten test cases
            (
                &ROPSTEN_CHAIN_CONFIG,
                *ROPSTEN_GENESIS_HASH,
                vec![
                    (0, id(0x30c7ddbc, 10)),            // Unsynced, last Frontier, Homestead and first Tangerine block
                    (9, id(0x30c7ddbc, 10)),            // Last Tangerine block
                    (10, id(0x63760190, 1700000)),      // First Spurious block
                    (1699999, id(0x63760190, 1700000)), // Last Spurious block
                    (1700000, id(0x3ea159c7, 4230000)), // First Byzantium block
                    (4229999, id(0x3ea159c7, 4230000)), // Last Byzantium block
                    (4230000, id(0x97b544f3, 4939394)), // First Constantinople block
                    (4939393, id(0x97b544f3, 4939394)), // Last Constantinople block
                    (4939394, id(0xd6e2149b, 6485846)), // First Petersburg block
                    (6485845, id(0xd6e2149b, 6485846)), // Last Petersburg block
                    (6485846, id(0x4bc66396, 7117117)), // First Istanbul block
                    (7117116, id(0x4bc66396, 7117117)), // Last Istanbul block
                    (7117117, id(0x6727ef90, 9812189)), // First Muir Glacier block
                    (9812188, id(0x6727ef90, 9812189)), // Last Muir Glacier block
                    (9812189, id(0xa157d377, 0)),       // First Berlin block
                    (10000000, id(0xa157d377, 0)),      // Future Berlin block
                ],
            ),
            // Rinkeby test cases
            (
                &RINKEBY_CHAIN_CONFIG,
                *RINKEBY_GENESIS_HASH,
                vec![
                    (0, id(0x3b8e0691, 1)),             // Unsynced, last Frontier block
                    (1, id(0x60949295, 2)),             // First and last Homestead block
                    (2, id(0x8bde40dd, 3)),             // First and last Tangerine block
                    (3, id(0xcb3a64bb, 1035301)),       // First Spurious block
                    (1035300, id(0xcb3a64bb, 1035301)), // Last Spurious block
                    (1035301, id(0x8d748b57, 3660663)), // First Byzantium block
                    (3660662, id(0x8d748b57, 3660663)), // Last Byzantium block
                    (3660663, id(0xe49cab14, 4321234)), // First Constantinople block
                    (4321233, id(0xe49cab14, 4321234)), // Last Constantinople block
                    (4321234, id(0xafec6b27, 5435345)), // First Petersburg block
                    (5435344, id(0xafec6b27, 5435345)), // Last Petersburg block
                    (5435345, id(0xcbdb8838, 8290928)), // First Istanbul block
                    (8290927, id(0xcbdb8838, 8290928)), // Last Istanbul block
                    (8290928, id(0x6910c8bd, 0)),       // First Berlin block
                    (10000000, id(0x6910c8bd, 0)),      // Future Berlin block
                ],
            ),
            // Goerli test cases
            (
                &GOERLI_CHAIN_CONFIG,
                *GOERLI_GENESIS_HASH,
                vec![
                    (0, id(0xa3f5ab08, 1561651)),       // Unsynced, last Frontier, Homestead, Tangerine, Spurious, Byzantium, Constantinople and first Petersburg block
                    (1561650, id(0xa3f5ab08, 1561651)), // Last Petersburg block
                    (1561651, id(0xc25efa5c, 4460644)), // First Istanbul block
                    (4460643, id(0xc25efa5c, 4460644)), // Last Istanbul block
                    (4460644, id(0x757a1c47, 0)),       // First Berlin block
                    (5000000, id(0x757a1c47, 0)),       // Future Berlin block
                ],
            ),
        ];
        for (i, (config, genesis, cases)) in tests.iter().enumerate() {
            for (j, (head, want)) in cases.iter().enumerate() {
                let have = new_id(config, genesis, *head);
                assert_eq!(have, *want, "test {i}, case {j}: fork ID mismatch: have {:x?}, want {:x?}", have, want);
            }
        }
    }

    /// TestValidation tests that a local peer correctly validates and accepts a remote fork ID.
    #[test]
    fn test_validation() {
        use Error::*;
        let tests: Vec<(u64, ID, Option<Error>)> = vec![
            // Local is mainnet Petersburg, remote announces the same. No future fork is announced.
            (7987396, id(0x668db0af, 0), None),
            // Local is mainnet Petersburg, remote announces the same. Remote also announces a next fork
            // at block 0xffffffff, but that is uncertain.
            (7987396, id(0x668db0af, u64::MAX), None),
            // Local is mainnet currently in Byzantium only (so it's aware of Petersburg), remote announces
            // also Byzantium, but it's not yet aware of Petersburg (e.g. non updated node before the fork).
            // In this case we don't know if Petersburg passed yet or not.
            (7279999, id(0xa00bc324, 0), None),
            // Local is mainnet currently in Byzantium only (so it's aware of Petersburg), remote announces
            // also Byzantium, and it's also aware of Petersburg (e.g. updated node before the fork). We
            // don't know if Petersburg passed yet (will pass) or not.
            (7279999, id(0xa00bc324, 7280000), None),
            // Local is mainnet currently in Byzantium only (so it's aware of Petersburg), remote announces
            // also Byzantium, and it's also aware of some random fork (e.g. misconfigured Petersburg). As
            // neither forks passed at neither nodes, they may mismatch, but we still connect for now.
            (7279999, id(0xa00bc324, u64::MAX), None),
            // Local is mainnet Petersburg, remote announces Byzantium + knowledge about Petersburg. Remote
            // is simply out of sync, accept.
            (7987396, id(0xa00bc324, 7280000), None),
            // Local is mainnet Petersburg, remote announces Spurious + knowledge about Byzantium. Remote
            // is definitely out of sync. It may or may not need the Petersburg update, we don't know yet.
            (7987396, id(0x3edd5b10, 4370000), None),
            // Local is mainnet Byzantium, remote announces Petersburg. Local is out of sync, accept.
            (7279999, id(0x668db0af, 0), None),
            // Local is mainnet Spurious, remote announces Byzantium, but is not aware of Petersburg. Local
            // out of sync. Local also knows about a future fork, but that is uncertain yet.
            (4369999, id(0xa00bc324, 0), None),
            // Local is mainnet Petersburg. remote announces Byzantium but is not aware of further forks.
            // Remote needs software update.
            (7987396, id(0xa00bc324, 0), Some(RemoteStale)),
            // Local is mainnet Petersburg, and isn't aware of more forks. Remote announces Petersburg +
            // 0xffffffff. Local needs software update, reject.
            (7987396, id(0x5cddc0e1, 0), Some(LocalIncompatibleOrStale)),
            // Local is mainnet Byzantium, and is aware of Petersburg. Remote announces Petersburg +
            // 0xffffffff. Local needs software update, reject.
            (7279999, id(0x5cddc0e1, 0), Some(LocalIncompatibleOrStale)),
            // Local is mainnet Petersburg, remote is Rinkeby Petersburg.
            (7987396, id(0xafec6b27, 0), Some(LocalIncompatibleOrStale)),
            // Local is mainnet Berlin, far in the future. Remote announces Gopherium (non existing fork)
            // at some future block 88888888, for itself, but past block for local. Local is incompatible.
            //
            // This case detects non-upgraded nodes with majority hash power (typical Ropsten mess).
            (88888888, id(0x0eb440f6, 88888888), Some(LocalIncompatibleOrStale)),
            // Local is mainnet Byzantium. Remote is also in Byzantium, but announces Gopherium (non existing
            // fork) at block 7279999, before Petersburg. Local is incompatible.
            (7279999, id(0xa00bc324, 7279999), Some(LocalIncompatibleOrStale)),
        ];
        for (i, (head, fid, err)) in tests.into_iter().enumerate() {
            let filter = new_filter_fn(&MAINNET_CHAIN_CONFIG, &MAINNET_GENESIS_HASH, move || head);
            assert_eq!(filter(fid).err(), err, "test {i}: validation error mismatch");
        }
    }

    /// Tests that IDs are properly RLP encoded (specifically important because we use uint32 to
    /// store the hash, but we need to encode it as [4]byte).
    #[test]
    fn test_encoding() {
        let tests = [
            (id(0, 0), "c6840000000080"),
            (id(0xdeadbeef, 0xBADDCAFE), "ca84deadbeef84baddcafe"),
            (id(u32::MAX, u64::MAX), "ce84ffffffff88ffffffffffffffff"),
        ];
        for (i, (fid, want)) in tests.iter().enumerate() {
            let mut have = Vec::new();
            fid.rlp_append(&mut have);
            assert_eq!(hex::encode(&have), *want, "test {i}: RLP mismatch");
        }
    }
}
