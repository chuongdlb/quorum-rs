//! Port of `params/config.go`: chain configuration, fork predicates, compatibility checks and
//! every Quorum addition (transitions, max code size config, privacy/gas-price switches, ...).

use crate::errors::ConfigError;
use crate::gojson::*;
use crate::protocol_params::MAX_CODE_SIZE;
use quorum_common::{keccak256_concat, Address, Hash, U256};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock};

pub const IBFT: &str = "ibft";
pub const QBFT: &str = "qbft";
pub const CONTRACT_MODE: &str = "contract";
pub const BLOCK_HEADER_MODE: &str = "blockheader";

fn h(s: &str) -> Hash {
    Hash::from_hex_lossy(s)
}
fn a(s: &str) -> Address {
    Address::from_hex_lossy(s)
}
fn n(v: u64) -> Option<U256> {
    Some(U256::from(v))
}

pub static MAINNET_GENESIS_HASH: LazyLock<Hash> =
    LazyLock::new(|| h("0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3"));
pub static ROPSTEN_GENESIS_HASH: LazyLock<Hash> =
    LazyLock::new(|| h("0x41941023680923e0fe4d74a34bdac8141f2540e3ae90623718e47d66d1ca4a2d"));
pub static RINKEBY_GENESIS_HASH: LazyLock<Hash> =
    LazyLock::new(|| h("0x6341fd3daf94b748c72ced5a5b26028f2474f5f00d824504e4fa37a75767e177"));
pub static GOERLI_GENESIS_HASH: LazyLock<Hash> =
    LazyLock::new(|| h("0xbf7e331f7f7c1dd2e05159666b3bf8bc7a8a3a9eb1d518969eab529dd9b88c1a"));
pub static YOLO_V3_GENESIS_HASH: LazyLock<Hash> =
    LazyLock::new(|| h("0xf1f2876e8500c77afcc03228757b39477eceffccf645b734967fe3c7e16967b7"));

/// Go `TrustedCheckpoints`.
pub static TRUSTED_CHECKPOINTS: LazyLock<HashMap<Hash, &'static TrustedCheckpoint>> = LazyLock::new(|| {
    let mut m: HashMap<Hash, &'static TrustedCheckpoint> = HashMap::new();
    m.insert(*MAINNET_GENESIS_HASH, &MAINNET_TRUSTED_CHECKPOINT);
    m.insert(*ROPSTEN_GENESIS_HASH, &ROPSTEN_TRUSTED_CHECKPOINT);
    m.insert(*RINKEBY_GENESIS_HASH, &RINKEBY_TRUSTED_CHECKPOINT);
    m.insert(*GOERLI_GENESIS_HASH, &GOERLI_TRUSTED_CHECKPOINT);
    m
});

/// Go `CheckpointOracles`.
pub static CHECKPOINT_ORACLES: LazyLock<HashMap<Hash, &'static CheckpointOracleConfig>> = LazyLock::new(|| {
    let mut m: HashMap<Hash, &'static CheckpointOracleConfig> = HashMap::new();
    m.insert(*MAINNET_GENESIS_HASH, &MAINNET_CHECKPOINT_ORACLE);
    m.insert(*ROPSTEN_GENESIS_HASH, &ROPSTEN_CHECKPOINT_ORACLE);
    m.insert(*RINKEBY_GENESIS_HASH, &RINKEBY_CHECKPOINT_ORACLE);
    m.insert(*GOERLI_GENESIS_HASH, &GOERLI_CHECKPOINT_ORACLE);
    m
});

/// MainnetChainConfig is the chain parameters to run a node on the main network.
pub static MAINNET_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(1),
    homestead_block: n(1_150_000),
    dao_fork_block: n(1_920_000),
    dao_fork_support: true,
    eip150_block: n(2_463_000),
    eip150_hash: h("0x2086799aeebeae135c246c65021c82b4e15a2c451340993aacfd2751886514f0"),
    eip155_block: n(2_675_000),
    eip158_block: n(2_675_000),
    byzantium_block: n(4_370_000),
    constantinople_block: n(7_280_000),
    petersburg_block: n(7_280_000),
    istanbul_block: n(9_069_000),
    muir_glacier_block: n(9_200_000),
    berlin_block: n(12_244_000),
    ethash: Some(EthashConfig),
    ..Default::default()
});

pub static MAINNET_TRUSTED_CHECKPOINT: LazyLock<TrustedCheckpoint> = LazyLock::new(|| TrustedCheckpoint {
    section_index: 371,
    section_head: h("0x50fd3cec5376ede90ef9129772022690cd1467f22c18abb7faa11e793c51e9c9"),
    cht_root: h("0xb57b4b22a77b5930847b1ca9f62daa11eae6578948cb7b18997f2c0fe5757025"),
    bloom_root: h("0xa338f8a868a194fa90327d0f5877f656a9f3640c618d2a01a01f2e76ef9ef954"),
});

pub static MAINNET_CHECKPOINT_ORACLE: LazyLock<CheckpointOracleConfig> = LazyLock::new(|| CheckpointOracleConfig {
    address: a("0x9a9070028361F7AAbeB3f2F2Dc07F82C4a98A02a"),
    signers: vec![
        a("0x1b2C260efc720BE89101890E4Db589b44E950527"), // Peter
        a("0x78d1aD571A1A09D60D9BBf25894b44e4C8859595"), // Martin
        a("0x286834935f4A8Cfb4FF4C77D5770C2775aE2b0E7"), // Zsolt
        a("0xb86e2B0Ab5A4B1373e40c51A7C712c70Ba2f9f8E"), // Gary
        a("0x0DF8fa387C602AE62559cC4aFa4972A7045d6707"), // Guillaume
    ],
    threshold: 2,
});

/// RopstenChainConfig contains the chain parameters to run a node on the Ropsten test network.
pub static ROPSTEN_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(3),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: true,
    eip150_block: n(0),
    eip150_hash: h("0x41941023680923e0fe4d74a34bdac8141f2540e3ae90623718e47d66d1ca4a2d"),
    eip155_block: n(10),
    eip158_block: n(10),
    byzantium_block: n(1_700_000),
    constantinople_block: n(4_230_000),
    petersburg_block: n(4_939_394),
    istanbul_block: n(6_485_846),
    muir_glacier_block: n(7_117_117),
    berlin_block: n(9_812_189),
    ethash: Some(EthashConfig),
    ..Default::default()
});

pub static ROPSTEN_TRUSTED_CHECKPOINT: LazyLock<TrustedCheckpoint> = LazyLock::new(|| TrustedCheckpoint {
    section_index: 279,
    section_head: h("0x4a4912848d4c06090097073357c10015d11c6f4544a0f93cbdd584701c3b7d58"),
    cht_root: h("0x9053b7867ae921e80a4e2f5a4b15212e4af3d691ca712fb33dc150e9c6ea221c"),
    bloom_root: h("0x3dc04cb1be7ddc271f3f83469b47b76184a79d7209ef51d85b1539ea6d25a645"),
});

pub static ROPSTEN_CHECKPOINT_ORACLE: LazyLock<CheckpointOracleConfig> = LazyLock::new(|| CheckpointOracleConfig {
    address: a("0xEF79475013f154E6A65b54cB2742867791bf0B84"),
    signers: vec![
        a("0x32162F3581E88a5f62e8A61892B42C46E2c18f7b"), // Peter
        a("0x78d1aD571A1A09D60D9BBf25894b44e4C8859595"), // Martin
        a("0x286834935f4A8Cfb4FF4C77D5770C2775aE2b0E7"), // Zsolt
        a("0xb86e2B0Ab5A4B1373e40c51A7C712c70Ba2f9f8E"), // Gary
        a("0x0DF8fa387C602AE62559cC4aFa4972A7045d6707"), // Guillaume
    ],
    threshold: 2,
});

/// RinkebyChainConfig contains the chain parameters to run a node on the Rinkeby test network.
pub static RINKEBY_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(4),
    homestead_block: n(1),
    dao_fork_block: None,
    dao_fork_support: true,
    eip150_block: n(2),
    eip150_hash: h("0x9b095b36c15eaf13044373aef8ee0bd3a382a5abb92e402afa44b8249c3a90e9"),
    eip155_block: n(3),
    eip158_block: n(3),
    byzantium_block: n(1_035_301),
    constantinople_block: n(3_660_663),
    petersburg_block: n(4_321_234),
    istanbul_block: n(5_435_345),
    muir_glacier_block: None,
    berlin_block: n(8_290_928),
    clique: Some(CliqueConfig { period: 15, epoch: 30000, allowed_future_block_time: 0 }),
    ..Default::default()
});

pub static RINKEBY_TRUSTED_CHECKPOINT: LazyLock<TrustedCheckpoint> = LazyLock::new(|| TrustedCheckpoint {
    section_index: 254,
    section_head: h("0x0cba01dd71baa22ac8fa0b105bc908e94f9ecfbc79b4eb97427fe07b5851dd10"),
    cht_root: h("0x5673d8fc49c9c7d8729068640e4b392d46952a5a38798973bac1cf1d0d27ad7d"),
    bloom_root: h("0x70e01232b66df9a7778ae3291c9217afb9a2d9f799f32d7b912bd37e7bce83a8"),
});

pub static RINKEBY_CHECKPOINT_ORACLE: LazyLock<CheckpointOracleConfig> = LazyLock::new(|| CheckpointOracleConfig {
    address: a("0xebe8eFA441B9302A0d7eaECc277c09d20D684540"),
    signers: vec![
        a("0xd9c9cd5f6779558b6e0ed4e6acf6b1947e7fa1f3"), // Peter
        a("0x78d1aD571A1A09D60D9BBf25894b44e4C8859595"), // Martin
        a("0x286834935f4A8Cfb4FF4C77D5770C2775aE2b0E7"), // Zsolt
        a("0xb86e2B0Ab5A4B1373e40c51A7C712c70Ba2f9f8E"), // Gary
    ],
    threshold: 2,
});

/// GoerliChainConfig contains the chain parameters to run a node on the Goerli test network.
pub static GOERLI_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(5),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: true,
    eip150_block: n(0),
    eip155_block: n(0),
    eip158_block: n(0),
    byzantium_block: n(0),
    constantinople_block: n(0),
    petersburg_block: n(0),
    istanbul_block: n(1_561_651),
    muir_glacier_block: None,
    berlin_block: n(4_460_644),
    clique: Some(CliqueConfig { period: 15, epoch: 30000, allowed_future_block_time: 0 }),
    ..Default::default()
});

pub static GOERLI_TRUSTED_CHECKPOINT: LazyLock<TrustedCheckpoint> = LazyLock::new(|| TrustedCheckpoint {
    section_index: 138,
    section_head: h("0xb7ea0566abd7d0def5b3c9afa3431debb7bb30b65af35f106ca93a59e6c859a7"),
    cht_root: h("0x378c7ea9081242beb982e2e39567ba12f2ed3e59e5aba3f9db1d595646d7c9f4"),
    bloom_root: h("0x523c169286cfca52e8a6579d8c35dc8bf093412d8a7478163bfa81ae91c2492d"),
});

pub static GOERLI_CHECKPOINT_ORACLE: LazyLock<CheckpointOracleConfig> = LazyLock::new(|| CheckpointOracleConfig {
    address: a("0x18CA0E045F0D772a851BC7e48357Bcaab0a0795D"),
    signers: vec![
        a("0x4769bcaD07e3b938B7f43EB7D278Bc7Cb9efFb38"), // Peter
        a("0x78d1aD571A1A09D60D9BBf25894b44e4C8859595"), // Martin
        a("0x286834935f4A8Cfb4FF4C77D5770C2775aE2b0E7"), // Zsolt
        a("0xb86e2B0Ab5A4B1373e40c51A7C712c70Ba2f9f8E"), // Gary
        a("0x0DF8fa387C602AE62559cC4aFa4972A7045d6707"), // Guillaume
    ],
    threshold: 2,
});

/// YoloV3ChainConfig contains the chain parameters to run a node on the YOLOv3 test network.
pub static YOLO_V3_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: Some(U256::from_be_slice(b"yolov3x")),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: true,
    eip150_block: n(0),
    eip155_block: n(0),
    eip158_block: n(0),
    byzantium_block: n(0),
    constantinople_block: n(0),
    petersburg_block: n(0),
    istanbul_block: n(0),
    muir_glacier_block: None,
    berlin_block: None, // Don't enable Berlin directly, we're YOLOing it
    yolo_v3_block: n(0),
    clique: Some(CliqueConfig { period: 15, epoch: 30000, allowed_future_block_time: 0 }),
    ..Default::default()
});

/// AllEthashProtocolChanges contains every protocol change (EIPs) introduced
/// and accepted by the Ethereum core developers into the Ethash consensus.
pub static ALL_ETHASH_PROTOCOL_CHANGES: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(1337),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: false,
    eip150_block: n(0),
    eip150_hash: Hash::ZERO,
    eip155_block: n(0),
    eip158_block: n(0),
    byzantium_block: n(0),
    constantinople_block: n(0),
    petersburg_block: n(0),
    istanbul_block: n(0),
    muir_glacier_block: n(0),
    berlin_block: n(0),
    yolo_v3_block: None,
    ewasm_block: None,
    catalyst_block: None,
    ethash: Some(EthashConfig),
    clique: None,
    istanbul: None,
    ibft: None,
    qbft: None,
    transitions: Vec::new(),
    is_quorum: false,
    transaction_size_limit: 32,
    max_code_size: 35,
    qip714_block: n(0),
    max_code_size_change_block: n(0),
    max_code_size_config: Vec::new(),
    privacy_enhancements_block: None,
    is_mps: false,
    privacy_precompile_block: None,
    enable_gas_price_block: None,
});

/// AllCliqueProtocolChanges contains every protocol change (EIPs) introduced
/// and accepted by the Ethereum core developers into the Clique consensus.
pub static ALL_CLIQUE_PROTOCOL_CHANGES: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(10),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: false,
    eip150_block: n(0),
    eip150_hash: Hash::ZERO,
    eip155_block: n(0),
    eip158_block: n(0),
    byzantium_block: n(0),
    constantinople_block: n(0),
    petersburg_block: n(0),
    istanbul_block: n(0),
    muir_glacier_block: n(0),
    berlin_block: n(0),
    yolo_v3_block: None,
    ewasm_block: None,
    catalyst_block: None,
    ethash: None,
    clique: Some(CliqueConfig { period: 0, epoch: 30000, allowed_future_block_time: 0 }),
    istanbul: None,
    ibft: None,
    qbft: None,
    transitions: Vec::new(),
    is_quorum: false,
    transaction_size_limit: 32,
    max_code_size: 32,
    qip714_block: n(0),
    max_code_size_change_block: n(0),
    max_code_size_config: Vec::new(),
    privacy_enhancements_block: None,
    is_mps: false,
    privacy_precompile_block: None,
    enable_gas_price_block: None,
});

/// Quorum chainID should 10
pub static TEST_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| ChainConfig {
    chain_id: n(10),
    homestead_block: n(0),
    dao_fork_block: None,
    dao_fork_support: false,
    eip150_block: n(0),
    eip150_hash: Hash::ZERO,
    eip155_block: n(0),
    eip158_block: n(0),
    byzantium_block: n(0),
    constantinople_block: n(0),
    petersburg_block: n(0),
    istanbul_block: n(0),
    muir_glacier_block: n(0),
    berlin_block: n(0),
    yolo_v3_block: None,
    ewasm_block: None,
    catalyst_block: None,
    ethash: Some(EthashConfig),
    clique: None,
    istanbul: None,
    ibft: None,
    qbft: None,
    transitions: Vec::new(),
    is_quorum: false,
    transaction_size_limit: 32,
    max_code_size: 32,
    qip714_block: n(0),
    max_code_size_change_block: n(0),
    max_code_size_config: Vec::new(),
    privacy_enhancements_block: None,
    is_mps: false,
    privacy_precompile_block: None,
    enable_gas_price_block: None,
});

/// Go `TestRules` = `TestChainConfig.Rules(new(big.Int))`.
pub static TEST_RULES: LazyLock<Rules> = LazyLock::new(|| TEST_CHAIN_CONFIG.rules(&U256::ZERO));

fn quorum_test_config(is_mps: bool) -> ChainConfig {
    ChainConfig {
        chain_id: n(10),
        homestead_block: n(0),
        dao_fork_block: None,
        dao_fork_support: false,
        eip150_block: n(0),
        eip150_hash: Hash::ZERO,
        eip155_block: n(0),
        eip158_block: n(0),
        byzantium_block: n(0),
        constantinople_block: n(0),
        petersburg_block: n(0),
        istanbul_block: n(0),
        muir_glacier_block: None,
        berlin_block: None,
        yolo_v3_block: None,
        ewasm_block: None,
        catalyst_block: None,
        ethash: Some(EthashConfig),
        clique: None,
        istanbul: None,
        ibft: None,
        qbft: None,
        transitions: Vec::new(),
        is_quorum: true,
        transaction_size_limit: 64,
        max_code_size: 32,
        qip714_block: n(0),
        max_code_size_change_block: n(0),
        max_code_size_config: Vec::new(),
        privacy_enhancements_block: n(0),
        is_mps,
        privacy_precompile_block: None,
        enable_gas_price_block: None,
    }
}

pub static QUORUM_TEST_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| quorum_test_config(false));
pub static QUORUM_MPS_TEST_CHAIN_CONFIG: LazyLock<ChainConfig> = LazyLock::new(|| quorum_test_config(true));

/// TrustedCheckpoint represents a set of post-processed trie roots (CHT and
/// BloomTrie) associated with the appropriate section index and head hash.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TrustedCheckpoint {
    #[serde(rename = "sectionIndex")]
    pub section_index: u64,
    #[serde(rename = "sectionHead")]
    pub section_head: Hash,
    #[serde(rename = "chtRoot")]
    pub cht_root: Hash,
    #[serde(rename = "bloomRoot")]
    pub bloom_root: Hash,
}

impl TrustedCheckpoint {
    /// Go `HashEqual`.
    pub fn hash_equal(&self, hash: &Hash) -> bool {
        if self.empty() {
            return *hash == Hash::ZERO;
        }
        self.hash() == *hash
    }

    /// Go `Hash`: keccak256(sectionIndex(8, BE) || sectionHead || chtRoot || bloomRoot).
    pub fn hash(&self) -> Hash {
        keccak256_concat(&[
            &self.section_index.to_be_bytes(),
            &self.section_head.0,
            &self.cht_root.0,
            &self.bloom_root.0,
        ])
    }

    /// Go `Empty`.
    pub fn empty(&self) -> bool {
        self.section_head == Hash::ZERO || self.cht_root == Hash::ZERO || self.bloom_root == Hash::ZERO
    }

    fn from_value(v: &Value) -> R<Self> {
        let mut out = Self::default();
        if let Some(o) = Obj::new(v, "TrustedCheckpoint")? {
            out.section_index = o.u64("sectionIndex")?;
            out.section_head = o.hash("sectionHead")?;
            out.cht_root = o.hash("chtRoot")?;
            out.bloom_root = o.hash("bloomRoot")?;
        }
        Ok(out)
    }
}

impl<'de> Deserialize<'de> for TrustedCheckpoint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Self::from_value(&v).map_err(serde::de::Error::custom)
    }
}

/// CheckpointOracleConfig represents a set of checkpoint contract (which acts as an oracle)
/// config which used for light client checkpoint syncing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckpointOracleConfig {
    pub address: Address,
    /// Go serialises a nil slice as `null`; an empty one as `[]` (not distinguished here).
    pub signers: Vec<Address>,
    pub threshold: u64,
}

impl<'de> Deserialize<'de> for CheckpointOracleConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        (|| -> R<Self> {
            let mut out = Self::default();
            if let Some(o) = Obj::new(&v, "CheckpointOracleConfig")? {
                out.address = o.address("address")?;
                out.signers = o.address_list("signers")?.unwrap_or_default();
                out.threshold = o.u64("threshold")?;
            }
            Ok(out)
        })()
        .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MaxCodeConfigStruct {
    #[serde(serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub block: Option<U256>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub size: u64,
}

impl MaxCodeConfigStruct {
    fn from_value(v: &Value) -> R<Self> {
        let mut out = Self::default();
        if let Some(o) = Obj::new(v, "MaxCodeConfigStruct")? {
            out.block = o.big("block")?;
            out.size = o.u64("size")?;
        }
        Ok(out)
    }
}

/// math.HexOrDecimal256: marshals a 256-bit integer as `0x` hex, unmarshals hex or decimal text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HexOrDecimal256(pub U256);

impl Serialize for HexOrDecimal256 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("0x{:x}", self.0))
    }
}

impl HexOrDecimal256 {
    /// Go `math.ParseBig256`: decimal or `0x` hex, leading zeros accepted, "" is zero.
    pub fn parse(s: &str) -> Option<U256> {
        if s.is_empty() {
            return Some(U256::ZERO);
        }
        let (digits, radix) = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(rest) => (rest, 16),
            None => (s, 10),
        };
        // Go's big.Int.SetString also accepts a leading '+' (and '-', which a U256 cannot hold).
        let digits = digits.strip_prefix('+').unwrap_or(digits);
        if digits.is_empty() {
            return None;
        }
        U256::from_str_radix(digits, radix).ok()
    }
}

impl<'de> Deserialize<'de> for HexOrDecimal256 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        match Self::parse(&s) {
            Some(v) => Ok(HexOrDecimal256(v)),
            None => Err(serde::de::Error::custom(format!("invalid hex or decimal integer {s:?}"))),
        }
    }
}

/// ChainConfig is the core config which determines the blockchain settings.
///
/// ChainConfig is stored in the database on a per block basis. This means
/// that any network, identified by its genesis block, can have its own
/// set of configuration options.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ChainConfig {
    #[serde(rename = "chainId", serialize_with = "ser_opt_big")]
    pub chain_id: Option<U256>, // chainId identifies the current chain and is used for replay protection

    #[serde(rename = "homesteadBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub homestead_block: Option<U256>, // Homestead switch block (nil = no fork, 0 = already homestead)

    #[serde(rename = "daoForkBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub dao_fork_block: Option<U256>, // TheDAO hard-fork switch block (nil = no fork)
    #[serde(rename = "daoForkSupport", skip_serializing_if = "is_false")]
    pub dao_fork_support: bool, // Whether the nodes supports or opposes the DAO hard-fork

    // EIP150 implements the Gas price changes (https://github.com/ethereum/EIPs/issues/150)
    #[serde(rename = "eip150Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub eip150_block: Option<U256>, // EIP150 HF block (nil = no fork)
    /// Go `omitempty` never omits arrays, so the hash is always emitted.
    #[serde(rename = "eip150Hash")]
    pub eip150_hash: Hash, // EIP150 HF hash (needed for header only clients as only gas pricing changed)

    #[serde(rename = "eip155Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub eip155_block: Option<U256>, // EIP155 HF block
    #[serde(rename = "eip158Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub eip158_block: Option<U256>, // EIP158 HF block

    #[serde(rename = "byzantiumBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub byzantium_block: Option<U256>, // Byzantium switch block (nil = no fork, 0 = already on byzantium)
    #[serde(rename = "constantinopleBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub constantinople_block: Option<U256>, // Constantinople switch block (nil = no fork, 0 = already activated)
    #[serde(rename = "petersburgBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub petersburg_block: Option<U256>, // Petersburg switch block (nil = same as Constantinople)
    #[serde(rename = "istanbulBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub istanbul_block: Option<U256>, // Istanbul switch block (nil = no fork, 0 = already on istanbul)
    #[serde(rename = "muirGlacierBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub muir_glacier_block: Option<U256>, // Eip-2384 (bomb delay) switch block (nil = no fork, 0 = already activated)
    #[serde(rename = "berlinBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub berlin_block: Option<U256>, // Berlin switch block (nil = no fork, 0 = already on berlin)

    #[serde(rename = "yoloV3Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub yolo_v3_block: Option<U256>, // YOLO v3: Gas repricings
    #[serde(rename = "ewasmBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub ewasm_block: Option<U256>, // EWASM switch block (nil = no fork, 0 = already activated)
    #[serde(rename = "catalystBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub catalyst_block: Option<U256>, // Catalyst switch block (nil = no fork, 0 = already on catalyst)

    // Various consensus engines
    #[serde(skip_serializing_if = "is_none")]
    pub ethash: Option<EthashConfig>,
    #[serde(skip_serializing_if = "is_none")]
    pub clique: Option<CliqueConfig>,
    #[serde(skip_serializing_if = "is_none")]
    pub istanbul: Option<IstanbulConfig>, // Quorum
    #[serde(skip_serializing_if = "is_none")]
    pub ibft: Option<IBFTConfig>, // Quorum
    #[serde(skip_serializing_if = "is_none")]
    pub qbft: Option<QBFTConfig>, // Quorum

    // Start of Quorum specific configs
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub transitions: Vec<Transition>, // Quorum - transition config based on the block number
    #[serde(rename = "isQuorum")]
    pub is_quorum: bool, // Quorum flag
    #[serde(rename = "txnSizeLimit")]
    pub transaction_size_limit: u64, // Quorum - transaction size limit
    #[serde(rename = "maxCodeSize")]
    pub max_code_size: u64, // Quorum - maximum CodeSize of contract

    // QIP714Block implements the permissions related changes
    #[serde(rename = "qip714Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub qip714_block: Option<U256>,
    #[serde(rename = "maxCodeSizeChangeBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub max_code_size_change_block: Option<U256>,
    // to track multiple changes to maxCodeSize
    #[serde(rename = "maxCodeSizeConfig", skip_serializing_if = "is_empty_slice")]
    pub max_code_size_config: Vec<MaxCodeConfigStruct>,
    #[serde(rename = "privacyEnhancementsBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub privacy_enhancements_block: Option<U256>,
    #[serde(rename = "isMPS")]
    pub is_mps: bool, // multiple private states flag
    #[serde(rename = "privacyPrecompileBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub privacy_precompile_block: Option<U256>, // Switch block to enable privacy precompiled contract to process privacy marker transactions
    #[serde(rename = "enableGasPriceBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub enable_gas_price_block: Option<U256>, // Switch block to enable usage of gas price
                                              // End of Quorum specific configs
}

impl<'de> Deserialize<'de> for ChainConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Self::from_value(&v).map_err(serde::de::Error::custom)
    }
}

impl ChainConfig {
    /// Decodes a config the way Go `json.Unmarshal` does (case-insensitive keys, `null` no-op,
    /// unknown keys ignored).
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let mut c = ChainConfig::default();
        let Some(o) = Obj::new(v, "ChainConfig")? else { return Ok(c) };
        c.chain_id = o.big("chainId")?;
        c.homestead_block = o.big("homesteadBlock")?;
        c.dao_fork_block = o.big("daoForkBlock")?;
        c.dao_fork_support = o.bool("daoForkSupport")?;
        c.eip150_block = o.big("eip150Block")?;
        c.eip150_hash = o.hash("eip150Hash")?;
        c.eip155_block = o.big("eip155Block")?;
        c.eip158_block = o.big("eip158Block")?;
        c.byzantium_block = o.big("byzantiumBlock")?;
        c.constantinople_block = o.big("constantinopleBlock")?;
        c.petersburg_block = o.big("petersburgBlock")?;
        c.istanbul_block = o.big("istanbulBlock")?;
        c.muir_glacier_block = o.big("muirGlacierBlock")?;
        c.berlin_block = o.big("berlinBlock")?;
        c.yolo_v3_block = o.big("yoloV3Block")?;
        c.ewasm_block = o.big("ewasmBlock")?;
        c.catalyst_block = o.big("catalystBlock")?;
        if let Some(v) = o.get("ethash") {
            Obj::new(v, "EthashConfig")?;
            c.ethash = Some(EthashConfig);
        }
        if let Some(v) = o.get("clique") {
            c.clique = Some(CliqueConfig::from_value(v)?);
        }
        if let Some(v) = o.get("istanbul") {
            c.istanbul = Some(IstanbulConfig::from_value(v)?);
        }
        if let Some(v) = o.get("ibft") {
            c.ibft = Some(IBFTConfig { bft: BFTConfig::from_value_embedded(v, "IBFTConfig")? });
        }
        if let Some(v) = o.get("qbft") {
            c.qbft = Some(QBFTConfig::from_value(v)?);
        }
        c.transitions = o.list("transitions", Transition::from_value)?;
        c.is_quorum = o.bool("isQuorum")?;
        c.transaction_size_limit = o.u64("txnSizeLimit")?;
        c.max_code_size = o.u64("maxCodeSize")?;
        c.qip714_block = o.big("qip714Block")?;
        c.max_code_size_change_block = o.big("maxCodeSizeChangeBlock")?;
        c.max_code_size_config = o.list("maxCodeSizeConfig", MaxCodeConfigStruct::from_value)?;
        c.privacy_enhancements_block = o.big("privacyEnhancementsBlock")?;
        c.is_mps = o.bool("isMPS")?;
        c.privacy_precompile_block = o.big("privacyPrecompileBlock")?;
        c.enable_gas_price_block = o.big("enableGasPriceBlock")?;
        Ok(c)
    }
}

/// EthashConfig is the consensus engine configs for proof-of-work based sealing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EthashConfig;

impl Serialize for EthashConfig {
    /// Go marshals the empty struct as `{}`.
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        s.serialize_struct("EthashConfig", 0)?.end()
    }
}

impl fmt::Display for EthashConfig {
    /// String implements the stringer interface, returning the consensus engine details.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ethash")
    }
}

/// CliqueConfig is the consensus engine configs for proof-of-authority based sealing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CliqueConfig {
    pub period: u64, // Number of seconds between blocks to enforce
    pub epoch: u64,  // Epoch length to reset votes and checkpoint
    /// Max time (in seconds) from current time allowed for blocks, before they're considered future blocks
    #[serde(rename = "allowedFutureBlockTime")]
    pub allowed_future_block_time: u64,
}

impl CliqueConfig {
    fn from_value(v: &Value) -> R<Self> {
        let mut out = Self::default();
        if let Some(o) = Obj::new(v, "CliqueConfig")? {
            out.period = o.u64("period")?;
            out.epoch = o.u64("epoch")?;
            out.allowed_future_block_time = o.u64("allowedFutureBlockTime")?;
        }
        Ok(out)
    }
}

impl fmt::Display for CliqueConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("clique")
    }
}

/// IstanbulConfig is the consensus engine configs for Istanbul based sealing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IstanbulConfig {
    pub epoch: u64, // Epoch length to reset votes and checkpoint
    #[serde(rename = "policy")]
    pub proposer_policy: u64, // The policy for proposer selection
    /// Number of confirmations required to move from one state to next [2F + 1 to Ceil(2N/3)]
    #[serde(rename = "ceil2Nby3Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub ceil2_nby3_block: Option<U256>,
    /// Fork block at which block confirmations are done using qbft consensus instead of ibft
    #[serde(rename = "testQBFTBlock", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub test_qbft_block: Option<U256>,
}

impl IstanbulConfig {
    fn from_value(v: &Value) -> R<Self> {
        let mut out = Self::default();
        if let Some(o) = Obj::new(v, "IstanbulConfig")? {
            out.epoch = o.u64("epoch")?;
            out.proposer_policy = o.u64("policy")?;
            out.ceil2_nby3_block = o.big("ceil2Nby3Block")?;
            out.test_qbft_block = o.big("testQBFTBlock")?;
        }
        Ok(out)
    }
}

impl fmt::Display for IstanbulConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("istanbul")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BFTConfig {
    #[serde(rename = "epochlength")]
    pub epoch_length: u64, // Number of blocks that should pass before pending validator votes are reset
    #[serde(rename = "blockperiodseconds")]
    pub block_period_seconds: u64, // Minimum time between two consecutive IBFT or QBFT blocks' timestamps in seconds
    #[serde(rename = "emptyblockperiodseconds", skip_serializing_if = "is_none")]
    pub empty_block_period_seconds: Option<u64>, // Minimum time between two consecutive IBFT or QBFT a block and empty block' timestamps in seconds
    #[serde(rename = "requesttimeoutseconds")]
    pub request_timeout_seconds: u64, // Minimum request timeout for each IBFT or QBFT round in milliseconds
    #[serde(rename = "policy")]
    pub proposer_policy: u64, // The policy for proposer selection
    #[serde(rename = "ceil2Nby3Block", serialize_with = "ser_opt_big", skip_serializing_if = "is_none")]
    pub ceil2_nby3_block: Option<U256>, // Number of confirmations required to move from one state to next [2F + 1 to Ceil(2N/3)]
    #[serde(rename = "validatorcontractaddress")]
    pub validator_contract_address: Address, // Smart contract address for list of validators
}

impl BFTConfig {
    /// The value Go sees for a nil embedded `*BFTConfig` field accessed through promotion would
    /// panic; this zero value is what callers get from [`IBFTConfig::bft`] instead.
    pub const ZERO: BFTConfig = BFTConfig {
        epoch_length: 0,
        block_period_seconds: 0,
        empty_block_period_seconds: None,
        request_timeout_seconds: 0,
        proposer_policy: 0,
        ceil2_nby3_block: None,
        validator_contract_address: Address([0u8; 20]),
    };

    const KEYS: [&'static str; 7] = [
        "epochlength",
        "blockperiodseconds",
        "emptyblockperiodseconds",
        "requesttimeoutseconds",
        "policy",
        "ceil2Nby3Block",
        "validatorcontractaddress",
    ];

    /// Decodes the embedded `*BFTConfig` of an `ibft`/`qbft` object. Go allocates the embedded
    /// pointer only when one of its keys is present in the JSON object.
    fn from_value_embedded(v: &Value, ty: &'static str) -> R<Option<Self>> {
        let Some(o) = Obj::new(v, ty)? else { return Ok(None) };
        if !Self::KEYS.iter().any(|k| o.has(k)) {
            return Ok(None);
        }
        Ok(Some(BFTConfig {
            epoch_length: o.u64("epochlength")?,
            block_period_seconds: o.u64("blockperiodseconds")?,
            empty_block_period_seconds: o.opt_u64("emptyblockperiodseconds")?,
            request_timeout_seconds: o.u64("requesttimeoutseconds")?,
            proposer_policy: o.u64("policy")?,
            ceil2_nby3_block: o.big("ceil2Nby3Block")?,
            validator_contract_address: o.address("validatorcontractaddress")?,
        }))
    }
}

/// Go `IBFTConfig{*BFTConfig}`: the embedded pointer is `None` for `&IBFTConfig{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IBFTConfig {
    #[serde(flatten)]
    pub bft: Option<BFTConfig>,
}

impl IBFTConfig {
    /// The promoted `BFTConfig` fields (zero values when the embedded pointer is nil; Go
    /// would panic on such an access).
    pub fn bft(&self) -> &BFTConfig {
        self.bft.as_ref().unwrap_or(&BFTConfig::ZERO)
    }
}

impl fmt::Display for IBFTConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("istanbul")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct QBFTConfig {
    #[serde(flatten)]
    pub bft: Option<BFTConfig>,
    #[serde(rename = "blockReward", skip_serializing_if = "is_none")]
    pub block_reward: Option<HexOrDecimal256>, // Reward from start, works only on QBFT consensus protocol
    #[serde(rename = "beneficiaryMode", skip_serializing_if = "is_none")]
    pub beneficiary_mode: Option<String>, // Mode for setting the beneficiary, either: list, besu, validators (beneficiary list is the list of validators)
    #[serde(rename = "miningBeneficiary", skip_serializing_if = "is_none")]
    pub mining_beneficiary: Option<Address>, // Wallet address that benefits at every new block (besu mode)
    #[serde(rename = "validatorselectionmode", skip_serializing_if = "is_none")]
    pub validator_selection_mode: Option<String>, // Select model for validators
    pub validators: Option<Vec<Address>>, // Validators list (`null` when nil)
    #[serde(rename = "maxRequestTimeoutSeconds")]
    pub max_request_timeout_seconds: Option<u64>, // The max round time (`null` when nil)
}

impl QBFTConfig {
    pub fn bft(&self) -> &BFTConfig {
        self.bft.as_ref().unwrap_or(&BFTConfig::ZERO)
    }

    fn from_value(v: &Value) -> R<Self> {
        let mut out = Self::default();
        if let Some(o) = Obj::new(v, "QBFTConfig")? {
            out.bft = BFTConfig::from_value_embedded(v, "QBFTConfig")?;
            out.block_reward = o.parsed("blockReward")?;
            out.beneficiary_mode = o.opt_string("beneficiaryMode")?;
            out.mining_beneficiary = o.parsed("miningBeneficiary")?;
            out.validator_selection_mode = o.opt_string("validatorselectionmode")?;
            out.validators = o.address_list("validators")?;
            out.max_request_timeout_seconds = o.opt_u64("maxRequestTimeoutSeconds")?;
        }
        Ok(out)
    }
}

impl fmt::Display for QBFTConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(QBFT)
    }
}

fn ser_arc_bool<S: Serializer>(v: &Option<Arc<bool>>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        None => s.serialize_none(),
        Some(b) => s.serialize_bool(**b),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Transition {
    #[serde(serialize_with = "ser_opt_big")]
    pub block: Option<U256>,
    #[serde(skip_serializing_if = "is_empty_str")]
    pub algorithm: String,
    #[serde(rename = "epochlength", skip_serializing_if = "is_zero_u64")]
    pub epoch_length: u64, // Number of blocks that should pass before pending validator votes are reset
    #[serde(rename = "blockperiodseconds", skip_serializing_if = "is_zero_u64")]
    pub block_period_seconds: u64, // Minimum time between two consecutive IBFT or QBFT blocks' timestamps in seconds
    #[serde(rename = "emptyblockperiodseconds", skip_serializing_if = "is_none")]
    pub empty_block_period_seconds: Option<u64>, // Minimum time between two consecutive IBFT or QBFT a block and empty block' timestamps in seconds
    #[serde(rename = "requesttimeoutseconds", skip_serializing_if = "is_zero_u64")]
    pub request_timeout_seconds: u64, // Minimum request timeout for each IBFT or QBFT round in milliseconds
    #[serde(rename = "contractsizelimit", skip_serializing_if = "is_zero_u64")]
    pub contract_size_limit: u64, // Maximum smart contract code size
    #[serde(rename = "validatorcontractaddress")]
    pub validator_contract_address: Address, // Smart contract address for list of validators
    pub validators: Option<Vec<Address>>, // List of validators (`null` when nil)
    #[serde(rename = "validatorselectionmode", skip_serializing_if = "is_empty_str")]
    pub validator_selection_mode: String, // Validator selection mode to switch to
    #[serde(rename = "enhancedPermissioningEnabled", skip_serializing_if = "is_none")]
    pub enhanced_permissioning_enabled: Option<bool>, // aka QIP714Block
    #[serde(rename = "privacyEnhancementsEnabled", skip_serializing_if = "is_none")]
    pub privacy_enhancements_enabled: Option<bool>, // privacy enhancements (mandatory party, private state validation)
    #[serde(rename = "privacyPrecompileEnabled", skip_serializing_if = "is_none")]
    pub privacy_precompile_enabled: Option<bool>, // enable marker transactions support
    #[serde(rename = "gasPriceEnabled", skip_serializing_if = "is_none")]
    pub gas_price_enabled: Option<bool>, // enable gas price
    #[serde(rename = "miner.gaslimit", skip_serializing_if = "is_zero_u64")]
    pub miner_gas_limit: u64, // Gas Limit
    /// Ceil(2N/3) is the default you need to explicitly use 2F + 1. Go holds a `*bool` and the
    /// compatibility check compares the *pointers*; `Arc` reproduces that identity semantics
    /// (clones share the pointer, separately decoded configs never do).
    #[serde(rename = "2FPlus1Enabled", serialize_with = "ser_arc_bool", skip_serializing_if = "is_none")]
    pub two_f_plus_one_enabled: Option<Arc<bool>>,
    #[serde(rename = "transactionSizeLimit", skip_serializing_if = "is_zero_u64")]
    pub transaction_size_limit: u64, // Modify TransactionSizeLimit
    #[serde(rename = "blockReward", skip_serializing_if = "is_none")]
    pub block_reward: Option<HexOrDecimal256>, // validation rewards
    #[serde(rename = "beneficiaryMode", skip_serializing_if = "is_none")]
    pub beneficiary_mode: Option<String>, // Mode for setting the beneficiary, either: list, besu, validators (beneficiary list is the list of validators)
    #[serde(rename = "miningBeneficiary", skip_serializing_if = "is_none")]
    pub mining_beneficiary: Option<Address>, // Wallet address that benefits at every new block (besu mode)
    #[serde(rename = "maxRequestTimeoutSeconds", skip_serializing_if = "is_none")]
    pub max_request_timeout_seconds: Option<u64>, // The max a timeout should be for a round change
}

impl Transition {
    /// Value of `TwoFPlusOneEnabled` (`nil` when unset).
    pub fn two_f_plus_one(&self) -> Option<bool> {
        self.two_f_plus_one_enabled.as_deref().copied()
    }

    fn from_value(v: &Value) -> R<Self> {
        let mut t = Transition::default();
        let Some(o) = Obj::new(v, "Transition")? else { return Ok(t) };
        t.block = o.big("block")?;
        t.algorithm = o.string("algorithm")?;
        t.epoch_length = o.u64("epochlength")?;
        t.block_period_seconds = o.u64("blockperiodseconds")?;
        t.empty_block_period_seconds = o.opt_u64("emptyblockperiodseconds")?;
        t.request_timeout_seconds = o.u64("requesttimeoutseconds")?;
        t.contract_size_limit = o.u64("contractsizelimit")?;
        t.validator_contract_address = o.address("validatorcontractaddress")?;
        t.validators = o.address_list("validators")?;
        t.validator_selection_mode = o.string("validatorselectionmode")?;
        t.enhanced_permissioning_enabled = o.opt_bool("enhancedPermissioningEnabled")?;
        t.privacy_enhancements_enabled = o.opt_bool("privacyEnhancementsEnabled")?;
        t.privacy_precompile_enabled = o.opt_bool("privacyPrecompileEnabled")?;
        t.gas_price_enabled = o.opt_bool("gasPriceEnabled")?;
        t.miner_gas_limit = o.u64("miner.gaslimit")?;
        t.two_f_plus_one_enabled = o.opt_bool("2FPlus1Enabled")?.map(Arc::new);
        t.transaction_size_limit = o.u64("transactionSizeLimit")?;
        t.block_reward = o.parsed("blockReward")?;
        t.beneficiary_mode = o.opt_string("beneficiaryMode")?;
        t.mining_beneficiary = o.parsed("miningBeneficiary")?;
        t.max_request_timeout_seconds = o.opt_u64("maxRequestTimeoutSeconds")?;
        Ok(t)
    }
}

/// `%v` of a `*big.Int`.
struct Big<'a>(&'a Option<U256>);
impl fmt::Display for Big<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            None => f.write_str("<nil>"),
            Some(v) => write!(f, "{v}"),
        }
    }
}

impl fmt::Display for ChainConfig {
    /// Go `ChainConfig.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let engine: String = if let Some(e) = &self.ethash {
            e.to_string()
        } else if let Some(e) = &self.clique {
            e.to_string()
        } else if let Some(e) = &self.istanbul {
            e.to_string()
        } else {
            "unknown".to_string()
        };
        write!(
            f,
            "{{ChainID: {} Homestead: {} DAO: {} DAOSupport: {} EIP150: {} EIP155: {} EIP158: {} Byzantium: {} IsQuorum: {} Constantinople: {} TransactionSizeLimit: {} MaxCodeSize: {} Petersburg: {} Istanbul: {}, Muir Glacier: {}, Berlin: {}  Catalyst: {} YOLO v3: {} PrivacyEnhancements: {} PrivacyPrecompile: {} EnableGasPriceBlock: {} Engine: {}}}",
            Big(&self.chain_id),
            Big(&self.homestead_block),
            Big(&self.dao_fork_block),
            self.dao_fork_support,
            Big(&self.eip150_block),
            Big(&self.eip155_block),
            Big(&self.eip158_block),
            Big(&self.byzantium_block),
            self.is_quorum,
            Big(&self.constantinople_block),
            self.transaction_size_limit,
            self.max_code_size,
            Big(&self.petersburg_block),
            Big(&self.istanbul_block),
            Big(&self.muir_glacier_block),
            Big(&self.berlin_block),
            Big(&self.catalyst_block),
            Big(&self.yolo_v3_block),
            Big(&self.privacy_enhancements_block),
            Big(&self.privacy_precompile_block),
            Big(&self.enable_gas_price_block),
            engine,
        )
    }
}

/// Go `isForked`: whether a fork scheduled at block `s` is active at the given head block.
pub fn is_forked(s: &Option<U256>, head: &U256) -> bool {
    match s {
        None => false,
        Some(s) => s <= head,
    }
}

/// Go `isForkIncompatible`: true if a fork scheduled at s1 cannot be rescheduled to block s2
/// because head is already past the fork.
fn is_fork_incompatible(s1: &Option<U256>, s2: &Option<U256>, head: &U256) -> bool {
    (is_forked(s1, head) || is_forked(s2, head)) && s1 != s2
}

fn config_num_equal(x: &Option<U256>, y: &Option<U256>) -> bool {
    x == y
}

type CompatResult = (Option<ConfigError>, U256, U256);

impl ChainConfig {
    /// Quorum - validate code size and transaction size limit.
    pub fn is_valid(&self) -> Result<(), ConfigError> {
        if self.transaction_size_limit < 32 || self.transaction_size_limit > 128 {
            return Err(ConfigError::Msg("Genesis transaction size limit must be between 32 and 128".into()));
        }
        if self.max_code_size != 0 && (self.max_code_size < 24 || self.max_code_size > 128) {
            return Err(ConfigError::Msg("Genesis max code size must be between 24 and 128".into()));
        }
        Ok(())
    }

    /// IsHomestead returns whether num is either equal to the homestead block or greater.
    pub fn is_homestead(&self, num: &U256) -> bool {
        is_forked(&self.homestead_block, num)
    }
    /// IsDAOFork returns whether num is either equal to the DAO fork block or greater.
    pub fn is_dao_fork(&self, num: &U256) -> bool {
        is_forked(&self.dao_fork_block, num)
    }
    /// IsEIP150 returns whether num is either equal to the EIP150 fork block or greater.
    pub fn is_eip150(&self, num: &U256) -> bool {
        is_forked(&self.eip150_block, num)
    }
    /// IsEIP155 returns whether num is either equal to the EIP155 fork block or greater.
    pub fn is_eip155(&self, num: &U256) -> bool {
        is_forked(&self.eip155_block, num)
    }
    /// IsEIP158 returns whether num is either equal to the EIP158 fork block or greater.
    pub fn is_eip158(&self, num: &U256) -> bool {
        is_forked(&self.eip158_block, num)
    }
    /// IsByzantium returns whether num is either equal to the Byzantium fork block or greater.
    pub fn is_byzantium(&self, num: &U256) -> bool {
        is_forked(&self.byzantium_block, num)
    }
    /// IsConstantinople returns whether num is either equal to the Constantinople fork block or greater.
    pub fn is_constantinople(&self, num: &U256) -> bool {
        is_forked(&self.constantinople_block, num)
    }
    /// IsMuirGlacier returns whether num is either equal to the Muir Glacier (EIP-2384) fork block or greater.
    pub fn is_muir_glacier(&self, num: &U256) -> bool {
        is_forked(&self.muir_glacier_block, num)
    }
    /// IsPetersburg returns whether num is either equal to or greater than the PetersburgBlock
    /// fork block, or the block is nil and Constantinople is active.
    pub fn is_petersburg(&self, num: &U256) -> bool {
        is_forked(&self.petersburg_block, num) || self.petersburg_block.is_none() && is_forked(&self.constantinople_block, num)
    }
    /// IsIstanbul returns whether num is either equal to the Istanbul fork block or greater.
    pub fn is_istanbul(&self, num: &U256) -> bool {
        is_forked(&self.istanbul_block, num)
    }
    /// IsBerlin returns whether num is either equal to the Berlin fork block or greater.
    pub fn is_berlin(&self, num: &U256) -> bool {
        is_forked(&self.berlin_block, num) || is_forked(&self.yolo_v3_block, num)
    }
    /// IsCatalyst returns whether num is either equal to the Merge fork block or greater.
    pub fn is_catalyst(&self, num: &U256) -> bool {
        is_forked(&self.catalyst_block, num)
    }
    /// IsEWASM returns whether num represents a block number after the EWASM fork.
    pub fn is_ewasm(&self, num: &U256) -> bool {
        is_forked(&self.ewasm_block, num)
    }

    /// Quorum: IsQIP714 returns whether num represents a block number where permissions is enabled.
    pub fn is_qip714(&self, num: &U256) -> bool {
        let mut enable = false;
        self.get_transition_value(num, |t| {
            if let Some(v) = t.enhanced_permissioning_enabled {
                enable = v;
            }
        });
        is_forked(&self.qip714_block, num) || enable
    }

    /// Quorum: GetMaxCodeSize returns maxCodeSize for the given block number.
    pub fn get_max_code_size(&self, num: &U256) -> usize {
        let mut max_code_size = MAX_CODE_SIZE;

        if !self.max_code_size_config.is_empty() {
            // Go logs a deprecation warning here.
            for data in &self.max_code_size_config {
                if data.block.unwrap_or(U256::ZERO) > *num {
                    break;
                }
                max_code_size = data.size as usize * 1024;
            }
        } else if self.max_code_size > 0 {
            if self.max_code_size_change_block.is_some() {
                // `Cmp(big.NewInt(0)) >= 0` is true for every non-negative value.
                if is_forked(&self.max_code_size_change_block, num) {
                    max_code_size = self.max_code_size as usize * 1024;
                }
            } else {
                max_code_size = self.max_code_size as usize * 1024;
            }
        }

        self.get_transition_value(num, |t| {
            if t.contract_size_limit != 0 {
                max_code_size = t.contract_size_limit as usize * 1024;
            }
        });

        max_code_size
    }

    /// Go `GetRewardAccount`.
    pub fn get_reward_account(&self, num: &U256, coinbase: &Address) -> Result<Address, ConfigError> {
        let mut beneficiary_mode = "validator".to_string();
        let mut mining_beneficiary = Address::ZERO;

        if let Some(q) = &self.qbft {
            if let Some(mb) = q.mining_beneficiary {
                mining_beneficiary = mb;
                beneficiary_mode = "fixed".to_string();
            }
        }

        if let Some(q) = &self.qbft {
            if let Some(m) = &q.beneficiary_mode {
                beneficiary_mode = m.clone();
            }
        }

        self.get_transition_value(num, |t| {
            if let Some(m) = &t.beneficiary_mode {
                if m == "validators" || m == "validator" {
                    beneficiary_mode = "validator".to_string();
                }
            }
            if let Some(mb) = t.mining_beneficiary {
                if t.beneficiary_mode.is_none() || t.beneficiary_mode.as_deref() == Some("fixed") {
                    mining_beneficiary = mb;
                    beneficiary_mode = "fixed".to_string();
                }
            }
        });

        match beneficiary_mode.to_lowercase().as_str() {
            "fixed" => Ok(mining_beneficiary),
            "validator" => Ok(*coinbase),
            _ => Err(ConfigError::Msg("BeneficiaryMode must be coinbase|fixed".into())),
        }
    }

    /// Go `GetBlockReward`.
    pub fn get_block_reward(&self, num: &U256) -> U256 {
        let mut block_reward = U256::ZERO;

        if let Some(q) = &self.qbft {
            if let Some(r) = &q.block_reward {
                block_reward = r.0;
            }
        }

        self.get_transition_value(num, |t| {
            if let Some(r) = &t.block_reward {
                block_reward = r.0;
            }
        });

        block_reward
    }

    /// Quorum: gets value at or after a transition (calls `callback` for every transition
    /// whose block is <= num, in order).
    pub fn get_transition_value<F: FnMut(&Transition)>(&self, num: &U256, mut callback: F) {
        for t in &self.transitions {
            if t.block.unwrap_or(U256::ZERO) > *num {
                break;
            }
            callback(t);
        }
    }

    /// Quorum: GetMinerMinGasLimit returns the miners minGasLimit for the given block number.
    pub fn get_miner_min_gas_limit(&self, num: &U256, default_value: u64) -> u64 {
        let mut min_gas_limit = default_value;
        for t in &self.transitions {
            if t.block.unwrap_or(U256::ZERO) > *num {
                break;
            }
            if t.miner_gas_limit != 0 {
                min_gas_limit = t.miner_gas_limit;
            }
        }
        min_gas_limit
    }

    /// Quorum: validates the maxCodeSizeConfig data passed in config.
    pub fn check_max_code_config_data(&self) -> Result<(), ConfigError> {
        if self.max_code_size != 0 || self.max_code_size_change_block.is_some() {
            return Err(ConfigError::Msg(
                "maxCodeSize & maxCodeSizeChangeBlock deprecated. Consider using maxCodeSizeConfig".into(),
            ));
        }
        // validate max code size data
        // 1. Code size should not be less than 24 and greater than 128
        // 2. block entries are in ascending order
        let mut prev_block = U256::ZERO;
        for data in &self.max_code_size_config {
            if data.size < 24 || data.size > 128 {
                return Err(ConfigError::Msg("Genesis max code size must be between 24 and 128".into()));
            }
            let Some(block) = data.block else {
                return Err(ConfigError::Msg("Block number not given in maxCodeSizeConfig data".into()));
            };
            if block < prev_block {
                return Err(ConfigError::Msg("invalid maxCodeSize detail, block order has to be ascending".into()));
            }
            prev_block = block;
        }
        Ok(())
    }

    /// Go `CheckTransitionsData`.
    pub fn check_transitions_data(&self) -> Result<(), ConfigError> {
        let mut is_qbft = self.qbft.is_some();
        let mut prev_block = U256::ZERO;
        for t in &self.transitions {
            let alg_is = |name: &str| t.algorithm.eq_ignore_ascii_case(name);
            if !t.algorithm.is_empty() && !alg_is(IBFT) && !alg_is(QBFT) {
                return Err(ConfigError::TransitionAlgorithm);
            }
            if !t.validator_selection_mode.is_empty()
                && t.validator_selection_mode != CONTRACT_MODE
                && t.validator_selection_mode != BLOCK_HEADER_MODE
            {
                return Err(ConfigError::ValidatorSelectionMode);
            }
            if let Some(ist) = &self.istanbul {
                if ist.test_qbft_block.is_some() && (alg_is(IBFT) || alg_is(QBFT)) {
                    return Err(ConfigError::TestQBFTBlockAndTransitions);
                }
            }
            if !self.max_code_size_config.is_empty() && t.contract_size_limit != 0 {
                return Err(ConfigError::MaxCodeSizeConfigAndTransitions);
            }
            if alg_is(QBFT) {
                is_qbft = true;
            }
            let Some(block) = t.block else {
                return Err(ConfigError::BlockNumberMissing);
            };
            if block < prev_block {
                return Err(ConfigError::BlockOrder);
            }
            if is_qbft && alg_is(IBFT) {
                return Err(ConfigError::Transition);
            }
            if t.contract_size_limit != 0 && (t.contract_size_limit < 24 || t.contract_size_limit > 128) {
                return Err(ConfigError::ContractSizeLimit);
            }
            if t.validator_contract_address != Address::ZERO && t.validator_selection_mode != CONTRACT_MODE {
                return Err(ConfigError::MissingValidatorSelectionMode);
            }
            // Go precedence: (limit != 0 && limit < 32) || limit > 128
            if (t.transaction_size_limit != 0 && t.transaction_size_limit < 32) || t.transaction_size_limit > 128 {
                return Err(ConfigError::TransactionSizeLimit);
            }
            if let Some(m) = &t.beneficiary_mode {
                if m != "fixed" && m != "validators" && !m.is_empty() && m != "list" {
                    return Err(ConfigError::BeneficiaryMode);
                }
            }
            prev_block = block;
        }
        Ok(())
    }

    /// Quorum: IsPrivacyEnhancementsEnabled returns whether num represents a block number after
    /// the PrivacyEnhancementsEnabled fork.
    pub fn is_privacy_enhancements_enabled(&self, num: &U256) -> bool {
        let mut enabled = false;
        self.get_transition_value(num, |t| {
            if let Some(v) = t.privacy_enhancements_enabled {
                enabled = v;
            }
        });
        is_forked(&self.privacy_enhancements_block, num) || enabled
    }

    /// Quorum: whether num represents a block number after the PrivacyPrecompileBlock.
    pub fn is_privacy_precompile_enabled(&self, num: &U256) -> bool {
        let mut enabled = false;
        self.get_transition_value(num, |t| {
            if let Some(v) = t.privacy_precompile_enabled {
                enabled = v;
            }
        });
        is_forked(&self.privacy_precompile_block, num) || enabled
    }

    /// Quorum: Go `GetTransactionSizeLimit`.
    pub fn get_transaction_size_limit(&self, num: &U256) -> u64 {
        let mut limit = 0u64;
        self.get_transition_value(num, |t| {
            limit = t.transaction_size_limit;
        });
        if limit == 0 {
            limit = self.transaction_size_limit;
        }
        if limit == 0 {
            limit = 64;
        }
        limit
    }

    /// Quorum: whether num represents a block number after the EnableGasPriceBlock.
    pub fn is_gas_price_enabled(&self, num: &U256) -> bool {
        let mut enabled = false;
        self.get_transition_value(num, |t| {
            if let Some(v) = t.gas_price_enabled {
                enabled = v;
            }
        });
        is_forked(&self.enable_gas_price_block, num) || enabled
    }

    /// CheckCompatible checks whether scheduled fork transitions have been imported with a
    /// mismatching chain configuration.
    pub fn check_compatible(&self, newcfg: &ChainConfig, height: u64, is_quorum_eip155_activated: bool) -> Option<ConfigCompatError> {
        let mut bhead = U256::from(height);

        // check if the maxCodesize data passed is compatible 1st
        // this is being handled separately as it can have breaks
        // at multiple block heights and cannot be handled with in
        // checkCompatible
        let (err, c_block, new_cfg_block) = is_max_code_size_config_compatible(self, newcfg, &bhead);
        if let Some(err) = err {
            return Some(new_compat_error(&err.to_string(), &Some(c_block), &Some(new_cfg_block)));
        }
        // compare the transitions data between the old and new config
        let (err, c_block, new_cfg_block) = is_transitions_config_compatible(self, newcfg, &bhead);
        if let Some(err) = err {
            return Some(new_compat_error(&err.to_string(), &Some(c_block), &Some(new_cfg_block)));
        }

        // Iterate checkCompatible to find the lowest conflict.
        let mut lasterr: Option<ConfigCompatError> = None;
        loop {
            let err = self.check_compatible_at(newcfg, &bhead, is_quorum_eip155_activated);
            match err {
                None => break,
                Some(e) => {
                    if let Some(l) = &lasterr {
                        if e.rewind_to == l.rewind_to {
                            break;
                        }
                    }
                    bhead = U256::from(e.rewind_to);
                    lasterr = Some(e);
                }
            }
        }
        lasterr
    }

    /// CheckConfigForkOrder checks that we don't "skip" any forks, geth isn't pluggable enough
    /// to guarantee that forks.
    pub fn check_config_fork_order(&self) -> Result<(), ConfigError> {
        struct Fork<'a> {
            name: &'static str,
            block: &'a Option<U256>,
            optional: bool, // if true, the fork may be nil and next fork is still allowed
        }
        let forks = [
            Fork { name: "homesteadBlock", block: &self.homestead_block, optional: false },
            Fork { name: "daoForkBlock", block: &self.dao_fork_block, optional: true },
            Fork { name: "eip150Block", block: &self.eip150_block, optional: false },
            Fork { name: "eip155Block", block: &self.eip155_block, optional: false },
            Fork { name: "eip158Block", block: &self.eip158_block, optional: false },
            Fork { name: "byzantiumBlock", block: &self.byzantium_block, optional: false },
            Fork { name: "constantinopleBlock", block: &self.constantinople_block, optional: false },
            Fork { name: "petersburgBlock", block: &self.petersburg_block, optional: false },
            Fork { name: "istanbulBlock", block: &self.istanbul_block, optional: false },
            Fork { name: "muirGlacierBlock", block: &self.muir_glacier_block, optional: true },
            Fork { name: "berlinBlock", block: &self.berlin_block, optional: false },
        ];
        let mut last: Option<&Fork> = None;
        for cur in &forks {
            if let Some(last) = last {
                // Next one must be higher number
                if last.block.is_none() && cur.block.is_some() {
                    return Err(ConfigError::Msg(format!(
                        "unsupported fork ordering: {} not enabled, but {} enabled at {}",
                        last.name,
                        cur.name,
                        Big(cur.block)
                    )));
                }
                if let (Some(lb), Some(cb)) = (last.block, cur.block) {
                    if lb > cb {
                        return Err(ConfigError::Msg(format!(
                            "unsupported fork ordering: {} enabled at {}, but {} enabled at {}",
                            last.name, lb, cur.name, cb
                        )));
                    }
                }
            }
            // If it was optional and not set, then ignore it
            if !cur.optional || cur.block.is_some() {
                last = Some(cur);
            }
        }
        Ok(())
    }

    fn check_compatible_at(&self, newcfg: &ChainConfig, head: &U256, is_quorum_eip155_activated: bool) -> Option<ConfigCompatError> {
        if is_fork_incompatible(&self.homestead_block, &newcfg.homestead_block, head) {
            return Some(new_compat_error("Homestead fork block", &self.homestead_block, &newcfg.homestead_block));
        }
        if is_fork_incompatible(&self.dao_fork_block, &newcfg.dao_fork_block, head) {
            return Some(new_compat_error("DAO fork block", &self.dao_fork_block, &newcfg.dao_fork_block));
        }
        if self.is_dao_fork(head) && self.dao_fork_support != newcfg.dao_fork_support {
            return Some(new_compat_error("DAO fork support flag", &self.dao_fork_block, &newcfg.dao_fork_block));
        }
        if is_fork_incompatible(&self.eip150_block, &newcfg.eip150_block, head) {
            return Some(new_compat_error("EIP150 fork block", &self.eip150_block, &newcfg.eip150_block));
        }
        if is_quorum_eip155_activated && self.chain_id.is_some() && is_fork_incompatible(&self.eip155_block, &newcfg.eip155_block, head) {
            return Some(new_compat_error("EIP155 fork block", &self.eip155_block, &newcfg.eip155_block));
        }
        if is_quorum_eip155_activated
            && self.chain_id.is_some()
            && self.is_eip155(head)
            && !config_num_equal(&self.chain_id, &newcfg.chain_id)
        {
            return Some(new_compat_error("EIP155 chain ID", &self.chain_id, &newcfg.chain_id));
        }
        if is_fork_incompatible(&self.eip158_block, &newcfg.eip158_block, head) {
            return Some(new_compat_error("EIP158 fork block", &self.eip158_block, &newcfg.eip158_block));
        }
        if self.is_eip158(head) && !config_num_equal(&self.chain_id, &newcfg.chain_id) {
            return Some(new_compat_error("EIP158 chain ID", &self.eip158_block, &newcfg.eip158_block));
        }
        if is_fork_incompatible(&self.byzantium_block, &newcfg.byzantium_block, head) {
            return Some(new_compat_error("Byzantium fork block", &self.byzantium_block, &newcfg.byzantium_block));
        }
        if is_fork_incompatible(&self.constantinople_block, &newcfg.constantinople_block, head) {
            return Some(new_compat_error("Constantinople fork block", &self.constantinople_block, &newcfg.constantinople_block));
        }
        if is_fork_incompatible(&self.petersburg_block, &newcfg.petersburg_block, head) {
            // the only case where we allow Petersburg to be set in the past is if it is equal to Constantinople
            // mainly to satisfy fork ordering requirements which state that Petersburg fork be set if Constantinople fork is set
            if is_fork_incompatible(&self.constantinople_block, &newcfg.petersburg_block, head) {
                return Some(new_compat_error("Petersburg fork block", &self.petersburg_block, &newcfg.petersburg_block));
            }
        }
        if is_fork_incompatible(&self.istanbul_block, &newcfg.istanbul_block, head) {
            return Some(new_compat_error("Istanbul fork block", &self.istanbul_block, &newcfg.istanbul_block));
        }
        if is_fork_incompatible(&self.muir_glacier_block, &newcfg.muir_glacier_block, head) {
            return Some(new_compat_error("Muir Glacier fork block", &self.muir_glacier_block, &newcfg.muir_glacier_block));
        }
        if is_fork_incompatible(&self.berlin_block, &newcfg.berlin_block, head) {
            return Some(new_compat_error("Berlin fork block", &self.berlin_block, &newcfg.berlin_block));
        }
        if is_fork_incompatible(&self.yolo_v3_block, &newcfg.yolo_v3_block, head) {
            return Some(new_compat_error("YOLOv3 fork block", &self.yolo_v3_block, &newcfg.yolo_v3_block));
        }
        if is_fork_incompatible(&self.ewasm_block, &newcfg.ewasm_block, head) {
            return Some(new_compat_error("ewasm fork block", &self.ewasm_block, &newcfg.ewasm_block));
        }
        if let (Some(c), Some(nc)) = (&self.istanbul, &newcfg.istanbul) {
            if is_fork_incompatible(&c.ceil2_nby3_block, &nc.ceil2_nby3_block, head) {
                return Some(new_compat_error("Ceil 2N/3 fork block", &c.ceil2_nby3_block, &nc.ceil2_nby3_block));
            }
            if is_fork_incompatible(&c.test_qbft_block, &nc.test_qbft_block, head) {
                return Some(new_compat_error("Test QBFT fork block", &c.test_qbft_block, &nc.test_qbft_block));
            }
        }
        if is_fork_incompatible(&self.qip714_block, &newcfg.qip714_block, head) {
            return Some(new_compat_error("permissions fork block", &self.qip714_block, &newcfg.qip714_block));
        }
        if newcfg.max_code_size_change_block.is_some()
            && is_fork_incompatible(&self.max_code_size_change_block, &newcfg.max_code_size_change_block, head)
        {
            return Some(new_compat_error(
                "max code size change fork block",
                &self.max_code_size_change_block,
                &newcfg.max_code_size_change_block,
            ));
        }
        if is_fork_incompatible(&self.privacy_enhancements_block, &newcfg.privacy_enhancements_block, head) {
            return Some(new_compat_error(
                "Privacy Enhancements fork block",
                &self.privacy_enhancements_block,
                &newcfg.privacy_enhancements_block,
            ));
        }
        if is_fork_incompatible(&self.privacy_precompile_block, &newcfg.privacy_precompile_block, head) {
            return Some(new_compat_error(
                "Privacy Precompile fork block",
                &self.privacy_precompile_block,
                &newcfg.privacy_precompile_block,
            ));
        }
        None
    }

    /// Rules ensures c's ChainID is not nil.
    pub fn rules(&self, num: &U256) -> Rules {
        Rules {
            chain_id: self.chain_id.unwrap_or(U256::ZERO),
            is_homestead: self.is_homestead(num),
            is_eip150: self.is_eip150(num),
            is_eip155: self.is_eip155(num),
            is_eip158: self.is_eip158(num),
            is_byzantium: self.is_byzantium(num),
            is_constantinople: self.is_constantinople(num),
            is_petersburg: self.is_petersburg(num),
            is_istanbul: self.is_istanbul(num),
            is_berlin: self.is_berlin(num),
            is_catalyst: self.is_catalyst(num),
            // Quorum
            is_privacy_enhancements_enabled: self.is_privacy_enhancements_enabled(num),
            is_privacy_precompile: self.is_privacy_precompile_enabled(num),
            is_gas_price_enabled: self.is_gas_price_enabled(num),
        }
    }
}

/// Quorum: checks if changes to maxCodeSizeConfig proposed are compatible with already existing
/// genesis data.
fn is_max_code_size_config_compatible(c1: &ChainConfig, c2: &ChainConfig, head: &U256) -> CompatResult {
    let zero = (U256::ZERO, U256::ZERO);
    if c1.max_code_size_config.is_empty() && c2.max_code_size_config.is_empty() {
        // maxCodeSizeConfig not used. return
        return (None, zero.0, zero.1);
    }

    // existing config had maxCodeSizeConfig and new one does not have the same return error
    if !c1.max_code_size_config.is_empty() && c2.max_code_size_config.is_empty() {
        return (Some(ConfigError::Msg("genesis file missing max code size information".into())), *head, *head);
    }

    if !c2.max_code_size_config.is_empty() && c1.max_code_size_config.is_empty() {
        return (None, zero.0, zero.1);
    }

    // check the number of records below current head in both configs
    // if they do not match throw an error
    let below = |cfg: &[MaxCodeConfigStruct]| cfg.iter().take_while(|d| d.block.unwrap_or(U256::ZERO) <= *head).count();
    let c1_recs_below_head = below(&c1.max_code_size_config);
    let c2_recs_below_head = below(&c2.max_code_size_config);

    // if the count of past records is not matching return error
    if c1_recs_below_head != c2_recs_below_head {
        return (
            Some(ConfigError::Msg("maxCodeSizeConfig data incompatible. updating maxCodeSize for past".into())),
            *head,
            *head,
        );
    }

    // validate that each past record is matching exactly. if not return error
    for i in 0..c1_recs_below_head {
        if c1.max_code_size_config[i].block.unwrap_or(U256::ZERO) != c2.max_code_size_config[i].block.unwrap_or(U256::ZERO)
            || c1.max_code_size_config[i].size != c2.max_code_size_config[i].size
        {
            return (
                Some(ConfigError::Msg(
                    "maxCodeSizeConfig data incompatible. maxCodeSize historical data does not match".into(),
                )),
                *head,
                *head,
            );
        }
    }

    (None, zero.0, zero.1)
}

/// Quorum: checks if changes to transitions proposed are compatible with already existing
/// genesis data.
fn is_transitions_config_compatible(c1: &ChainConfig, c2: &ChainConfig, head: &U256) -> CompatResult {
    if c1.transitions.is_empty() && c2.transitions.is_empty() {
        // transitions not used. return
        return (None, U256::ZERO, U256::ZERO);
    }

    // existing config had Transitions and new one does not have the same return error
    if !c1.transitions.is_empty() && c2.transitions.is_empty() {
        return (Some(ConfigError::Msg("genesis file missing transitions information".into())), *head, *head);
    }

    if !c2.transitions.is_empty() && c1.transitions.is_empty() {
        return (None, U256::ZERO, U256::ZERO);
    }

    // check the number of records below current head in both configs
    // if they do not match throw an error
    let below = |cfg: &[Transition]| cfg.iter().take_while(|d| d.block.unwrap_or(U256::ZERO) <= *head).count();
    let c1_recs_below_head = below(&c1.transitions);
    let c2_recs_below_head = below(&c2.transitions);

    // if the count of past records is not matching return error
    if c1_recs_below_head != c2_recs_below_head {
        return (
            Some(ConfigError::Msg("transitions data incompatible. updating transitions for past".into())),
            *head,
            *head,
        );
    }

    // Go compares the `*bool` pointers of TwoFPlusOneEnabled, not the pointed-to values.
    fn ptr_eq(a: &Option<Arc<bool>>, b: &Option<Arc<bool>>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(x), Some(y)) => Arc::ptr_eq(x, y),
            _ => false,
        }
    }

    // validate that each past record is matching exactly. if not return error
    for i in 0..c1_recs_below_head {
        let (t1, t2) = (&c1.transitions[i], &c2.transitions[i]);
        // (Go calls this flag `isSameBlock` but it is true when the blocks DIFFER.)
        let diff_block = t1.block.unwrap_or(U256::ZERO) != t2.block.unwrap_or(U256::ZERO);
        let inc = |field: &str| (Some(ConfigError::TransitionIncompatible(field.to_string())), *head, *head);
        if diff_block || t1.algorithm != t2.algorithm {
            return inc("Algorithm");
        }
        if diff_block || t1.block_period_seconds != t2.block_period_seconds {
            return inc("BlockPeriodSeconds");
        }
        if diff_block || t1.request_timeout_seconds != t2.request_timeout_seconds {
            return inc("RequestTimeoutSeconds");
        }
        if diff_block || t1.epoch_length != t2.epoch_length {
            return inc("EpochLength");
        }
        if diff_block || t1.contract_size_limit != t2.contract_size_limit {
            return inc("ContractSizeLimit");
        }
        if diff_block || t1.validator_contract_address != t2.validator_contract_address {
            return inc("ValidatorContractAddress");
        }
        if diff_block || t1.validator_selection_mode != t2.validator_selection_mode {
            return inc("ValidatorSelectionMode");
        }
        if diff_block || t1.miner_gas_limit != t2.miner_gas_limit {
            return inc("Miner GasLimit");
        }
        if diff_block || !ptr_eq(&t1.two_f_plus_one_enabled, &t2.two_f_plus_one_enabled) {
            return inc("2FPlus1Enabled");
        }
        // Go repeats the MinerGasLimit comparison here under the "TransactionSizeLimit" label.
        if diff_block || t1.miner_gas_limit != t2.miner_gas_limit {
            return inc("TransactionSizeLimit");
        }
    }

    (None, U256::ZERO, U256::ZERO)
}

/// ConfigCompatError is raised if the locally-stored blockchain is initialised with a
/// ChainConfig that would alter the past.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigCompatError {
    pub what: String,
    // block numbers of the stored and new configurations
    pub stored_config: Option<U256>,
    pub new_config: Option<U256>,
    // the block number to which the local chain must be rewound to correct the error
    pub rewind_to: u64,
}

fn new_compat_error(what: &str, storedblock: &Option<U256>, newblock: &Option<U256>) -> ConfigCompatError {
    let rew: Option<U256> = match (storedblock, newblock) {
        (None, _) => *newblock,
        (Some(_), None) => *storedblock,
        (Some(s), Some(n)) => {
            if s < n {
                *storedblock
            } else {
                *newblock
            }
        }
    };
    let mut err = ConfigCompatError { what: what.to_string(), stored_config: *storedblock, new_config: *newblock, rewind_to: 0 };
    if let Some(rew) = rew {
        if rew > U256::ZERO {
            // Go: rew.Uint64() - 1 (low 64 bits)
            err.rewind_to = rew.as_limbs()[0].wrapping_sub(1);
        }
    }
    err
}

impl fmt::Display for ConfigCompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mismatching {} in database (have {}, want {}, rewindto {})",
            self.what,
            Big(&self.stored_config),
            Big(&self.new_config),
            self.rewind_to
        )
    }
}

impl std::error::Error for ConfigCompatError {}

/// Rules wraps ChainConfig and is merely syntactic sugar or can be used for functions
/// that do not have or require information about the block.
///
/// Rules is a one time interface meaning that it shouldn't be used in between transition
/// phases.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub chain_id: U256,
    pub is_homestead: bool,
    pub is_eip150: bool,
    pub is_eip155: bool,
    pub is_eip158: bool,
    pub is_byzantium: bool,
    pub is_constantinople: bool,
    pub is_petersburg: bool,
    pub is_istanbul: bool,
    pub is_berlin: bool,
    pub is_catalyst: bool,
    // Quorum
    pub is_privacy_enhancements_enabled: bool,
    pub is_privacy_precompile: bool,
    pub is_gas_price_enabled: bool,
}
