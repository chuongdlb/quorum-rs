//! Port of `tests/init.go`: the table of supported forks and their chain configs.

use quorum_common::U256;
use quorum_params::ChainConfig;
use std::fmt;

fn n(v: u64) -> Option<U256> {
    Some(U256::from(v))
}

/// Forks table defines supported forks and their chain config.
pub fn forks(name: &str) -> Option<ChainConfig> {
    let base = ChainConfig { chain_id: n(1), ..Default::default() };
    let homestead = ChainConfig { homestead_block: n(0), ..base.clone() };
    let eip150 = ChainConfig { eip150_block: n(0), ..homestead.clone() };
    let eip158 = ChainConfig { eip155_block: n(0), eip158_block: n(0), ..eip150.clone() };
    let byz = ChainConfig { dao_fork_block: n(0), byzantium_block: n(0), ..eip158.clone() };
    Some(match name {
        "Frontier" => base,
        "Homestead" => homestead,
        "EIP150" => eip150,
        "EIP158" => eip158,
        "Byzantium" => byz,
        "Constantinople" => ChainConfig { constantinople_block: n(0), petersburg_block: n(10000000), ..byz },
        "ConstantinopleFix" => ChainConfig { constantinople_block: n(0), petersburg_block: n(0), ..byz },
        "Istanbul" => ChainConfig { constantinople_block: n(0), petersburg_block: n(0), istanbul_block: n(0), ..byz },
        "FrontierToHomesteadAt5" => ChainConfig { homestead_block: n(5), ..base },
        "HomesteadToEIP150At5" => ChainConfig { homestead_block: n(0), eip150_block: n(5), ..base },
        "HomesteadToDaoAt5" => ChainConfig { homestead_block: n(0), dao_fork_block: n(5), dao_fork_support: true, ..base },
        "EIP158ToByzantiumAt5" => ChainConfig { byzantium_block: n(5), ..eip158 },
        "ByzantiumToConstantinopleAt5" => ChainConfig {
            homestead_block: n(0),
            eip150_block: n(0),
            eip155_block: n(0),
            eip158_block: n(0),
            byzantium_block: n(0),
            constantinople_block: n(5),
            ..base
        },
        "ByzantiumToConstantinopleFixAt5" => ChainConfig {
            homestead_block: n(0),
            eip150_block: n(0),
            eip155_block: n(0),
            eip158_block: n(0),
            byzantium_block: n(0),
            constantinople_block: n(5),
            petersburg_block: n(5),
            ..base
        },
        "ConstantinopleFixToIstanbulAt5" => ChainConfig {
            homestead_block: n(0),
            eip150_block: n(0),
            eip155_block: n(0),
            eip158_block: n(0),
            byzantium_block: n(0),
            constantinople_block: n(0),
            petersburg_block: n(0),
            istanbul_block: n(5),
            ..base
        },
        "YOLOv3" => ChainConfig {
            homestead_block: n(0),
            eip150_block: n(0),
            eip155_block: n(0),
            eip158_block: n(0),
            byzantium_block: n(0),
            constantinople_block: n(0),
            petersburg_block: n(0),
            istanbul_block: n(0),
            yolo_v3_block: n(0),
            ..base
        },
        // This specification is subject to change, but is for now identical to YOLOv3
        // for cross-client testing purposes
        "Berlin" => ChainConfig {
            homestead_block: n(0),
            eip150_block: n(0),
            eip155_block: n(0),
            eip158_block: n(0),
            byzantium_block: n(0),
            constantinople_block: n(0),
            petersburg_block: n(0),
            istanbul_block: n(0),
            berlin_block: n(0),
            ..base
        },
        _ => return None,
    })
}

const FORK_NAMES: &[&str] = &[
    "Berlin",
    "Byzantium",
    "ByzantiumToConstantinopleAt5",
    "ByzantiumToConstantinopleFixAt5",
    "Constantinople",
    "ConstantinopleFix",
    "ConstantinopleFixToIstanbulAt5",
    "EIP150",
    "EIP158",
    "EIP158ToByzantiumAt5",
    "Frontier",
    "FrontierToHomesteadAt5",
    "Homestead",
    "HomesteadToDaoAt5",
    "HomesteadToEIP150At5",
    "Istanbul",
    "YOLOv3",
];

/// Returns the set of defined fork names (sorted)
pub fn available_forks() -> Vec<String> {
    FORK_NAMES.iter().map(|s| s.to_string()).collect()
}

/// UnsupportedForkError is returned when a test requests a fork that isn't implemented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedForkError {
    pub name: String,
}

impl fmt::Display for UnsupportedForkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unsupported fork {}", quorum_common::math::go_quote(&self.name))
    }
}

impl std::error::Error for UnsupportedForkError {}
