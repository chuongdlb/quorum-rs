//! Port of `core/genesis.go`, `gen_genesis.go`, `gen_genesis_account.go` and `genesis_alloc.go`.

use quorum_common::hexutil;
use quorum_common::math::HexOrDecimal256;
use quorum_common::{Address, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_params::{
    ChainConfig, ConfigCompatError, ConfigError, GENESIS_GAS_LIMIT, GOERLI_CHAIN_CONFIG, GOERLI_GENESIS_HASH,
    MAINNET_CHAIN_CONFIG, MAINNET_GENESIS_HASH, RINKEBY_CHAIN_CONFIG, RINKEBY_GENESIS_HASH, ROPSTEN_CHAIN_CONFIG,
    ROPSTEN_GENESIS_HASH, YOLO_V3_CHAIN_CONFIG, YOLO_V3_GENESIS_HASH, ALL_CLIQUE_PROTOCOL_CHANGES,
    ALL_ETHASH_PROTOCOL_CHANGES,
};
use quorum_rlp::{Decodable, ListDecoder};
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{encode_nonce, Block, Header};
use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::stack_hasher::StackTrieHasher;

/// Go `errGenesisNoConfig`.
pub const ERR_GENESIS_NO_CONFIG: &str = "genesis has no chain configuration";

/// Genesis specifies the header fields, state of a genesis block. It also defines hard
/// fork switch-over blocks through the chain configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Genesis {
    pub config: Option<ChainConfig>,
    pub nonce: u64,
    pub timestamp: u64,
    pub extra_data: Vec<u8>,
    pub gas_limit: u64,
    pub difficulty: Option<U256>,
    pub mixhash: Hash,
    pub coinbase: Address,
    pub alloc: GenesisAlloc,

    // These fields are used for consensus tests. Please don't use them in actual genesis blocks.
    pub number: u64,
    pub gas_used: u64,
    pub parent_hash: Hash,
}

/// GenesisAlloc specifies the initial state that is part of the genesis block.
pub type GenesisAlloc = BTreeMap<Address, GenesisAccount>;

/// GenesisAccount is an account in the state of the genesis block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GenesisAccount {
    pub code: Vec<u8>,
    pub storage: BTreeMap<Hash, Hash>,
    pub balance: U256,
    pub nonce: u64,
    /// for tests
    pub private_key: Vec<u8>,
}

/// GenesisMismatchError is raised when trying to overwrite an existing genesis block with an
/// incompatible one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenesisMismatchError {
    pub stored: Hash,
    pub new: Hash,
}

impl fmt::Display for GenesisMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "database contains incompatible genesis (have {}, new {})", hex::encode(self.stored.as_bytes()), hex::encode(self.new.as_bytes()))
    }
}

/// The errors `SetupGenesisBlock` can return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupError {
    /// `errGenesisNoConfig`
    NoConfig,
    Mismatch(GenesisMismatchError),
    /// `*params.ConfigCompatError`
    Compat(ConfigCompatError),
    Config(ConfigError),
    Other(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SetupError::NoConfig => f.write_str(ERR_GENESIS_NO_CONFIG),
            SetupError::Mismatch(e) => write!(f, "{e}"),
            SetupError::Compat(e) => write!(f, "{e}"),
            SetupError::Config(e) => write!(f, "{e}"),
            SetupError::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for SetupError {}

impl From<ConfigError> for SetupError {
    fn from(e: ConfigError) -> Self {
        SetupError::Config(e)
    }
}

// ----------------------------------------------------------------------------- JSON (Go gencodec)

fn hex_u64(v: u64) -> String {
    format!("{v:#x}")
}

fn hex_u256(v: &U256) -> String {
    // Go `HexOrDecimal256.MarshalText`: fmt.Sprintf("%#x", (*big.Int)(i)), "0x0" for zero
    format!("{v:#x}")
}

impl Serialize for GenesisAccount {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        if !self.code.is_empty() {
            m.serialize_entry("code", &hexutil::encode(&self.code))?;
        }
        if !self.storage.is_empty() {
            let st: BTreeMap<String, String> =
                self.storage.iter().map(|(k, v)| (hexutil::encode(k.as_bytes()), hexutil::encode(v.as_bytes()))).collect();
            m.serialize_entry("storage", &st)?;
        }
        m.serialize_entry("balance", &hex_u256(&self.balance))?;
        if self.nonce != 0 {
            m.serialize_entry("nonce", &hex_u64(self.nonce))?;
        }
        if !self.private_key.is_empty() {
            m.serialize_entry("secretKey", &hexutil::encode(&self.private_key))?;
        }
        m.end()
    }
}

impl Serialize for Genesis {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("config", &self.config)?;
        m.serialize_entry("nonce", &hex_u64(self.nonce))?;
        m.serialize_entry("timestamp", &hex_u64(self.timestamp))?;
        m.serialize_entry("extraData", &hexutil::encode(&self.extra_data))?;
        m.serialize_entry("gasLimit", &hex_u64(self.gas_limit))?;
        m.serialize_entry("difficulty", &self.difficulty.as_ref().map(hex_u256))?;
        m.serialize_entry("mixHash", &hexutil::encode(self.mixhash.as_bytes()))?;
        m.serialize_entry("coinbase", &hexutil::encode(self.coinbase.as_bytes()))?;
        let alloc: BTreeMap<String, &GenesisAccount> = self.alloc.iter().map(|(k, v)| (hex::encode(k.as_bytes()), v)).collect();
        m.serialize_entry("alloc", &alloc)?;
        m.serialize_entry("number", &hex_u64(self.number))?;
        m.serialize_entry("gasUsed", &hex_u64(self.gas_used))?;
        m.serialize_entry("parentHash", &hexutil::encode(self.parent_hash.as_bytes()))?;
        m.end()
    }
}

impl Genesis {
    /// Go `json.Marshal(genesis)`.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("genesis serialization")
    }

    /// Go `json.Unmarshal(data, &genesis)` (the generated `UnmarshalJSON`).
    pub fn from_json(data: &[u8]) -> Result<Genesis, String> {
        let v: Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
        genesis_from_value(&v)
    }
}

/// Go's encoding/json matches object keys case-insensitively (exact match preferred).
fn field<'a>(o: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    let v = o.get(name).or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))?;
    if v.is_null() {
        None
    } else {
        Some(v)
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `json: cannot unmarshal <kind> into Go struct field <Struct>.<field> of type <gotype>`
fn type_error(v: &Value, strukt: &str, name: &str, gotype: &str) -> String {
    format!("json: cannot unmarshal {} into Go struct field {strukt}.{name} of type {gotype}", json_kind(v))
}

fn text_of<'a>(v: &'a Value, strukt: &str, name: &str, gotype: &str) -> Result<&'a str, String> {
    v.as_str().ok_or_else(|| type_error(v, strukt, name, gotype))
}

fn hex_or_dec64(o: &serde_json::Map<String, Value>, strukt: &str, name: &str) -> Result<Option<u64>, String> {
    match field(o, name) {
        None => Ok(None),
        Some(v) => {
            let s = text_of(v, strukt, name, "math.HexOrDecimal64")?;
            quorum_common::math::HexOrDecimal64::unmarshal_text(s).map(|x| Some(x.0)).map_err(|e| e.to_string())
        }
    }
}

fn hex_or_dec256(o: &serde_json::Map<String, Value>, strukt: &str, name: &str) -> Result<Option<U256>, String> {
    match field(o, name) {
        None => Ok(None),
        Some(v) => {
            let s = text_of(v, strukt, name, "math.HexOrDecimal256")?;
            let n = HexOrDecimal256::unmarshal_text(s).map_err(|e| e.to_string())?;
            // (Go's *big.Int could hold a negative value; a U256 cannot)
            n.to_u256().map(Some).ok_or_else(|| format!("negative genesis integers are not supported: {s}"))
        }
    }
}

fn hex_bytes(o: &serde_json::Map<String, Value>, strukt: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
    match field(o, name) {
        None => Ok(None),
        Some(v) => {
            let s = text_of(v, strukt, name, "hexutil.Bytes")?;
            quorum_common::Bytes::unmarshal_text(s.as_bytes())
                .map(|b| Some(b.0))
                .map_err(|e| quorum_common::hexutil::wrap_type_error(e, "hexutil.Bytes").to_string())
        }
    }
}

fn fixed<const N: usize>(
    o: &serde_json::Map<String, Value>,
    strukt: &str,
    name: &str,
    gotype: &'static str,
) -> Result<Option<[u8; N]>, String> {
    match field(o, name) {
        None => Ok(None),
        Some(v) => {
            let s = text_of(v, strukt, name, gotype)?;
            let mut out = [0u8; N];
            hexutil::unmarshal_fixed_text(gotype, s.as_bytes(), &mut out)
                .map_err(|e| hexutil::wrap_type_error(e, gotype).to_string())?;
            Ok(Some(out))
        }
    }
}

/// Go `storageJSON.UnmarshalText`: allows less than 256 bits, padding on the left.
fn storage_json(text: &str) -> Result<Hash, String> {
    let text = text.strip_prefix("0x").unwrap_or(text);
    if text.len() > 64 {
        return Err(format!("too many hex characters in storage key/value {}", quorum_common::math::go_quote(text)));
    }
    // Go: offset := len(h) - len(text)/2; hex.Decode(h[offset:], text) (odd lengths fail in Decode)
    let bytes = hex::decode(text).map_err(|_| format!("invalid hex storage key/value {}", quorum_common::math::go_quote(text)))?;
    let mut out = [0u8; 32];
    out[32 - bytes.len()..].copy_from_slice(&bytes);
    Ok(Hash(out))
}

fn account_from_value(v: &Value) -> Result<GenesisAccount, String> {
    let o = v.as_object().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type core.GenesisAccount", json_kind(v)))?;
    let mut a = GenesisAccount::default();
    if let Some(c) = hex_bytes(o, "GenesisAccount", "code")? {
        a.code = c;
    }
    if let Some(st) = field(o, "storage") {
        let m = st.as_object().ok_or_else(|| type_error(st, "GenesisAccount", "storage", "map[core.storageJSON]core.storageJSON"))?;
        for (k, val) in m {
            let key = storage_json(k)?;
            let vs = val.as_str().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type core.storageJSON", json_kind(val)))?;
            a.storage.insert(key, storage_json(vs)?);
        }
    }
    match hex_or_dec256(o, "GenesisAccount", "balance")? {
        Some(b) => a.balance = b,
        None => return Err("missing required field 'balance' for GenesisAccount".into()),
    }
    if let Some(n) = hex_or_dec64(o, "GenesisAccount", "nonce")? {
        a.nonce = n;
    }
    if let Some(k) = hex_bytes(o, "GenesisAccount", "secretKey")? {
        a.private_key = k;
    }
    Ok(a)
}

/// Go `GenesisAlloc.UnmarshalJSON` / the alloc field of `Genesis.UnmarshalJSON`.
pub fn alloc_from_value(v: &Value) -> Result<GenesisAlloc, String> {
    let m = v.as_object().ok_or_else(|| type_error(v, "Genesis", "alloc", "map[common.UnprefixedAddress]core.GenesisAccount"))?;
    let mut alloc = GenesisAlloc::new();
    for (k, val) in m {
        let addr = quorum_common::UnprefixedAddress::unmarshal_text(k.as_bytes()).map_err(|e| e.to_string())?;
        alloc.insert(addr.0, account_from_value(val)?);
    }
    Ok(alloc)
}

fn genesis_from_value(v: &Value) -> Result<Genesis, String> {
    let o = v.as_object().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type core.Genesis", json_kind(v)))?;
    let mut g = Genesis::default();
    if let Some(c) = field(o, "config") {
        g.config = Some(serde_json::from_value::<ChainConfig>(c.clone()).map_err(|e| e.to_string())?);
    }
    if let Some(n) = hex_or_dec64(o, "Genesis", "nonce")? {
        g.nonce = n;
    }
    if let Some(n) = hex_or_dec64(o, "Genesis", "timestamp")? {
        g.timestamp = n;
    }
    if let Some(b) = hex_bytes(o, "Genesis", "extraData")? {
        g.extra_data = b;
    }
    match hex_or_dec64(o, "Genesis", "gasLimit")? {
        Some(n) => g.gas_limit = n,
        None => return Err("missing required field 'gasLimit' for Genesis".into()),
    }
    match hex_or_dec256(o, "Genesis", "difficulty")? {
        Some(d) => g.difficulty = Some(d),
        None => return Err("missing required field 'difficulty' for Genesis".into()),
    }
    if let Some(h) = fixed::<32>(o, "Genesis", "mixHash", "common.Hash")? {
        g.mixhash = Hash(h);
    }
    if let Some(a) = fixed::<20>(o, "Genesis", "coinbase", "common.Address")? {
        g.coinbase = Address(a);
    }
    match field(o, "alloc") {
        Some(a) => g.alloc = alloc_from_value(a)?,
        None => return Err("missing required field 'alloc' for Genesis".into()),
    }
    if let Some(n) = hex_or_dec64(o, "Genesis", "number")? {
        g.number = n;
    }
    if let Some(n) = hex_or_dec64(o, "Genesis", "gasUsed")? {
        g.gas_used = n;
    }
    if let Some(h) = fixed::<32>(o, "Genesis", "parentHash", "common.Hash")? {
        g.parent_hash = Hash(h);
    }
    Ok(g)
}

// ----------------------------------------------------------------------------- block / commit

impl Genesis {
    /// ToBlock creates the genesis block and writes state of a genesis specification to the
    /// given database (or discards it if `None`).
    pub fn to_block(&self, db: Option<Arc<dyn Database>>) -> Block {
        let db = db.unwrap_or_else(rawdb::new_memory_database);
        let sdb = StateDatabase::new(db);
        let statedb = StateDb::new(Hash::ZERO, sdb).expect("empty state");
        for (addr, account) in &self.alloc {
            statedb.add_balance(addr, &account.balance);
            statedb.set_code(addr, account.code.clone());
            statedb.set_nonce(addr, account.nonce);
            for (key, value) in &account.storage {
                statedb.set_state(addr, key, value);
            }
        }
        let root = statedb.intermediate_root(false);
        let mut head = Header {
            number: U256::from(self.number),
            nonce: encode_nonce(self.nonce),
            time: self.timestamp,
            parent_hash: self.parent_hash,
            extra: self.extra_data.clone(),
            gas_limit: self.gas_limit,
            gas_used: self.gas_used,
            difficulty: self.difficulty.unwrap_or_default(),
            mix_digest: self.mixhash,
            coinbase: self.coinbase,
            root,
            ..Default::default()
        };
        if self.gas_limit == 0 {
            head.gas_limit = GENESIS_GAS_LIMIT;
        }
        if self.difficulty.is_none() {
            head.difficulty = quorum_params::genesis_difficulty();
        }
        let _ = statedb.commit(false);
        statedb.database().trie_db().commit(root, true, None).expect("genesis trie commit");

        Block::new(&head, &[], &[], &[], &mut StackTrieHasher::new())
    }

    /// Commit writes the block and state of a genesis specification to the database. The
    /// block is committed as the canonical head block.
    pub fn commit(&self, db: &Arc<dyn Database>) -> Result<Block, SetupError> {
        let block = self.to_block(Some(db.clone()));
        if !block.header_ref().number.is_zero() {
            return Err(SetupError::Other("can't commit genesis block with number > 0".into()));
        }
        let config = self.config.clone().unwrap_or_else(|| ALL_ETHASH_PROTOCOL_CHANGES.clone());
        config.check_config_fork_order()?;
        let hash = block.hash();
        rawdb::write_td(&**db, &hash, block.number_u64(), &self.difficulty.unwrap_or_default());
        rawdb::write_block(&**db, &block);
        rawdb::write_receipts(&**db, &hash, block.number_u64(), &[]);
        rawdb::write_canonical_hash(&**db, &hash, block.number_u64());
        rawdb::write_head_block_hash(&**db, &hash);
        rawdb::write_head_fast_block_hash(&**db, &hash);
        rawdb::write_head_header_hash(&**db, &hash);
        rawdb::write_chain_config(&**db, &hash, Some(&config));
        Ok(block)
    }

    /// MustCommit writes the genesis block and state to db, panicking on error.
    pub fn must_commit(&self, db: &Arc<dyn Database>) -> Block {
        self.commit(db).expect("genesis commit")
    }

    fn config_or_default(&self, ghash: &Hash) -> ChainConfig {
        if let Some(c) = &self.config {
            return c.clone();
        }
        default_config_for(ghash)
    }
}

fn default_config_for(ghash: &Hash) -> ChainConfig {
    if *ghash == *MAINNET_GENESIS_HASH {
        MAINNET_CHAIN_CONFIG.clone()
    } else if *ghash == *ROPSTEN_GENESIS_HASH {
        ROPSTEN_CHAIN_CONFIG.clone()
    } else if *ghash == *RINKEBY_GENESIS_HASH {
        RINKEBY_CHAIN_CONFIG.clone()
    } else if *ghash == *GOERLI_GENESIS_HASH {
        GOERLI_CHAIN_CONFIG.clone()
    } else if *ghash == *YOLO_V3_GENESIS_HASH {
        YOLO_V3_CHAIN_CONFIG.clone()
    } else {
        ALL_ETHASH_PROTOCOL_CHANGES.clone()
    }
}

/// GenesisBlockForTesting creates and writes a block in which addr has the given wei balance.
pub fn genesis_block_for_testing(db: &Arc<dyn Database>, addr: Address, balance: U256) -> Block {
    let mut g = Genesis::default();
    g.alloc.insert(addr, GenesisAccount { balance, ..Default::default() });
    g.must_commit(db)
}

/// The outcome of `SetupGenesisBlock`: Go returns the chain configuration (never nil), the
/// genesis hash and an error, all at once.
#[derive(Debug)]
pub struct SetupResult {
    pub config: ChainConfig,
    pub hash: Hash,
    pub err: Option<SetupError>,
}

fn log_info(msg: &str) {
    eprintln!("INFO  {msg}");
}
fn log_warn(msg: &str) {
    eprintln!("WARN  {msg}");
}

/// SetupGenesisBlock writes or updates the genesis block in db.
/// The block that will be used is:
///
/// ```text
///                          genesis == nil       genesis != nil
///                       +------------------------------------------
///     db has no genesis |  main-net default  |  genesis
///     db has genesis    |  from DB           |  genesis (if compatible)
/// ```
///
/// The stored chain configuration will be updated if it is compatible (i.e. does not specify
/// a fork block below the local head block). In case of a conflict, the error is a
/// `ConfigCompatError` and the new, unwritten config is returned.
///
/// The returned chain configuration is never nil. As in Go, a custom `genesis` is updated in
/// place (the Quorum default transaction size limit).
pub fn setup_genesis_block(db: &Arc<dyn Database>, genesis: Option<&mut Genesis>) -> SetupResult {
    setup_genesis_block_with_override(db, genesis, None)
}

pub fn setup_genesis_block_with_override(db: &Arc<dyn Database>, genesis: Option<&mut Genesis>, override_berlin: Option<U256>) -> SetupResult {
    if let Some(g) = &genesis {
        if g.config.is_none() {
            return SetupResult { config: ALL_ETHASH_PROTOCOL_CHANGES.clone(), hash: Hash::ZERO, err: Some(SetupError::NoConfig) };
        }
    }
    let mut default_holder: Genesis;
    let mut genesis: Option<&mut Genesis> = genesis;
    // Just commit the new block if there is no stored genesis block.
    let stored = rawdb::read_canonical_hash(&**db, 0);
    if stored == Hash::ZERO {
        let g: &mut Genesis = match genesis.take() {
            None => {
                log_info("Writing default main-net genesis block");
                default_holder = default_genesis_block();
                &mut default_holder
            }
            Some(g) => {
                log_info("Writing custom genesis block");
                g
            }
        };
        let cfg = g.config.as_mut().unwrap();
        // Quorum: Set default transaction size limit if not set in genesis
        if cfg.transaction_size_limit == 0 {
            cfg.transaction_size_limit = 64;
        }

        // Check transaction size limit and max contract code size
        if let Err(e) = cfg.is_valid() {
            return SetupResult { config: cfg.clone(), hash: Hash::ZERO, err: Some(e.into()) };
        }
        // /Quorum

        let config = g.config.clone().unwrap();
        return match g.commit(db) {
            Err(e) => SetupResult { config, hash: Hash::ZERO, err: Some(e) },
            Ok(block) => {
                check_and_print_privacy_enhancements_warning(&config);
                SetupResult { config, hash: block.hash(), err: None }
            }
        };
    }
    // We have the genesis block in database(perhaps in ancient database) but the
    // corresponding state is missing.
    let header = rawdb::read_header(&**db, &stored, 0);
    let root = header.as_ref().map(|h| h.root).unwrap_or_default();
    if StateDb::new(root, StateDatabase::with_config(db.clone(), None)).is_err() {
        let g_owned: Genesis;
        let g: &Genesis = match &genesis {
            Some(g) => g,
            None => {
                g_owned = default_genesis_block();
                &g_owned
            }
        };
        // Ensure the stored genesis matches with the given one.
        let hash = g.to_block(None).hash();
        if hash != stored {
            return SetupResult {
                config: g.config.clone().unwrap_or_default(),
                hash,
                err: Some(SetupError::Mismatch(GenesisMismatchError { stored, new: hash })),
            };
        }
        return match g.commit(db) {
            Err(e) => SetupResult { config: g.config.clone().unwrap_or_default(), hash, err: Some(e) },
            Ok(block) => SetupResult { config: g.config.clone().unwrap_or_default(), hash: block.hash(), err: None },
        };
    }
    // Check whether the genesis block is already written.
    if let Some(g) = &genesis {
        let hash = g.to_block(None).hash();
        if hash != stored {
            return SetupResult {
                config: g.config.clone().unwrap_or_default(),
                hash,
                err: Some(SetupError::Mismatch(GenesisMismatchError { stored, new: hash })),
            };
        }
    }
    // Get the existing chain configuration.
    let mut newcfg = match &genesis {
        Some(g) => g.config_or_default(&stored),
        None => default_config_for(&stored),
    };
    if let Some(b) = override_berlin {
        newcfg.berlin_block = Some(b);
    }
    if let Err(e) = newcfg.check_config_fork_order() {
        return SetupResult { config: newcfg, hash: Hash::ZERO, err: Some(e.into()) };
    }
    let storedcfg = match rawdb::read_chain_config(&**db, &stored) {
        Some(c) => c,
        None => {
            log_warn("Found genesis block without chain config");
            rawdb::write_chain_config(&**db, &stored, Some(&newcfg));
            check_and_print_privacy_enhancements_warning(&newcfg);
            return SetupResult { config: newcfg, hash: stored, err: None };
        }
    };
    // Special case: don't change the existing config of a non-mainnet chain if no new config
    // is supplied. These chains would get AllProtocolChanges (and a compat error) if we just
    // continued here.
    if genesis.is_none() && stored != *MAINNET_GENESIS_HASH {
        return SetupResult { config: storedcfg, hash: stored, err: None };
    }
    // Check config compatibility and write the config. Compatibility errors are returned to
    // the caller unless we're already at block zero.
    let head_hash = rawdb::read_head_header_hash(&**db);
    let height = match rawdb::read_header_number(&**db, &head_hash) {
        Some(h) => h,
        None => {
            return SetupResult {
                config: newcfg,
                hash: stored,
                err: Some(SetupError::Other("missing block number for head header hash".into())),
            }
        }
    };
    if storedcfg.is_mps != newcfg.is_mps && height > 0 {
        // TODO once we implement the MPS upgrade logic the error message should be updated (to reflect the other ways of setting the IsMPS flag value)
        return SetupResult {
            config: newcfg,
            hash: stored,
            err: Some(SetupError::Other(
                "the IsMPS (multiple private states support) flag once configured at block height 0 cannot be changed".into(),
            )),
        };
    }
    let compat_err = storedcfg.check_compatible(&newcfg, height, rawdb::get_is_quorum_eip155_activated(&**db));
    if let Some(ce) = compat_err {
        if height != 0 && ce.rewind_to != 0 {
            return SetupResult { config: newcfg, hash: stored, err: Some(SetupError::Compat(ce)) };
        }
    }
    rawdb::write_chain_config(&**db, &stored, Some(&newcfg));

    // Quorum
    if storedcfg.privacy_enhancements_block.is_none() {
        check_and_print_privacy_enhancements_warning(&newcfg);
    }
    // End Quorum

    SetupResult { config: newcfg, hash: stored, err: None }
}

fn check_and_print_privacy_enhancements_warning(config: &ChainConfig) {
    if let Some(b) = &config.privacy_enhancements_block {
        log_warn(&format!(
            "Privacy enhancements have been enabled from block height {b}. Please ensure your privacy manager is upgraded and supports privacy enhancements (tessera version 1.*) otherwise your quorum node will fail to start."
        ));
    }
}

// ----------------------------------------------------------------------------- default genesis blocks

const MAINNET_ALLOC_DATA: &[u8] = include_bytes!("alloc/mainnet.rlp");
const ROPSTEN_ALLOC_DATA: &[u8] = include_bytes!("alloc/ropsten.rlp");
const RINKEBY_ALLOC_DATA: &[u8] = include_bytes!("alloc/rinkeby.rlp");
const GOERLI_ALLOC_DATA: &[u8] = include_bytes!("alloc/goerli.rlp");
const YOLOV3_ALLOC_DATA: &[u8] = include_bytes!("alloc/yolov3.rlp");

/// DefaultGenesisBlock returns the Ethereum main net genesis block.
pub fn default_genesis_block() -> Genesis {
    Genesis {
        config: Some(MAINNET_CHAIN_CONFIG.clone()),
        nonce: 66,
        extra_data: hexutil::must_decode("0x11bbe8db4e347b4e8c937c1c8370e4b5ed33adb3db69cbdb7a38e1e50b1b82fa"),
        gas_limit: 5000,
        difficulty: Some(U256::from(17179869184u64)),
        alloc: decode_prealloc(MAINNET_ALLOC_DATA),
        ..Default::default()
    }
}

/// DefaultRopstenGenesisBlock returns the Ropsten network genesis block.
pub fn default_ropsten_genesis_block() -> Genesis {
    Genesis {
        config: Some(ROPSTEN_CHAIN_CONFIG.clone()),
        nonce: 66,
        extra_data: hexutil::must_decode("0x3535353535353535353535353535353535353535353535353535353535353535"),
        gas_limit: 16777216,
        difficulty: Some(U256::from(1048576u64)),
        alloc: decode_prealloc(ROPSTEN_ALLOC_DATA),
        ..Default::default()
    }
}

/// DefaultRinkebyGenesisBlock returns the Rinkeby network genesis block.
pub fn default_rinkeby_genesis_block() -> Genesis {
    Genesis {
        config: Some(RINKEBY_CHAIN_CONFIG.clone()),
        timestamp: 1492009146,
        extra_data: hexutil::must_decode("0x52657370656374206d7920617574686f7269746168207e452e436172746d616e42eb768f2244c8811c63729a21a3569731535f067ffc57839b00206d1ad20c69a1981b489f772031b279182d99e65703f0076e4812653aab85fca0f00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        gas_limit: 4700000,
        difficulty: Some(U256::from(1u8)),
        alloc: decode_prealloc(RINKEBY_ALLOC_DATA),
        ..Default::default()
    }
}

/// DefaultGoerliGenesisBlock returns the Görli network genesis block.
pub fn default_goerli_genesis_block() -> Genesis {
    Genesis {
        config: Some(GOERLI_CHAIN_CONFIG.clone()),
        timestamp: 1548854791,
        extra_data: hexutil::must_decode("0x22466c6578692069732061207468696e6722202d204166726900000000000000e0a2bd4258d2768837baa26a28fe71dc079f84c70000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        gas_limit: 10485760,
        difficulty: Some(U256::from(1u8)),
        alloc: decode_prealloc(GOERLI_ALLOC_DATA),
        ..Default::default()
    }
}

pub fn default_yolo_v3_genesis_block() -> Genesis {
    // Full genesis: https://gist.github.com/holiman/c6ed9269dce28304ad176314caa75e97
    Genesis {
        config: Some(YOLO_V3_CHAIN_CONFIG.clone()),
        timestamp: 0x6027dd2e,
        extra_data: hexutil::must_decode("0x00000000000000000000000000000000000000000000000000000000000000001041afbcb359d5a8dc58c15b2ff51354ff8a217d0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        gas_limit: 0x47b760,
        difficulty: Some(U256::from(1u8)),
        alloc: decode_prealloc(YOLOV3_ALLOC_DATA),
        ..Default::default()
    }
}

/// DeveloperGenesisBlock returns the 'geth --dev' genesis block.
pub fn developer_genesis_block(period: u64, faucet: Address) -> Genesis {
    // Override the default period to the user requested one
    let mut config = ALL_CLIQUE_PROTOCOL_CHANGES.clone();
    config.clique.as_mut().expect("clique config").period = period;

    // Assemble and return the genesis with the precompiles and faucet pre-funded
    let mut extra = vec![0u8; 32];
    extra.extend_from_slice(faucet.as_bytes());
    extra.extend_from_slice(&[0u8; 65]); // crypto.SignatureLength
    let mut alloc = GenesisAlloc::new();
    for i in 1u8..=9 {
        alloc.insert(Address::from_slice(&[i]), GenesisAccount { balance: U256::from(1u8), ..Default::default() });
    }
    // 2^256 - 9
    let faucet_balance = U256::MAX - U256::from(8u8);
    alloc.insert(faucet, GenesisAccount { balance: faucet_balance, ..Default::default() });
    Genesis { config: Some(config), extra_data: extra, gas_limit: 11500000, difficulty: Some(U256::from(1u8)), alloc, ..Default::default() }
}

struct AllocEntry {
    addr: U256,
    balance: U256,
}

impl Decodable for AllocEntry {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let addr = l.next()?;
        let balance = l.next()?;
        l.finish()?;
        Ok(AllocEntry { addr, balance })
    }
}

fn decode_prealloc(data: &[u8]) -> GenesisAlloc {
    let mut b = data;
    let p: Vec<AllocEntry> = quorum_rlp::decode_vec(&mut b).expect("embedded genesis alloc");
    let mut ga = GenesisAlloc::new();
    for e in p {
        // common.BigToAddress: the (big-endian, unpadded) bytes of the integer, right aligned.
        let be: [u8; 32] = e.addr.to_be_bytes();
        ga.insert(Address::from_slice(&be), GenesisAccount { balance: e.balance, ..Default::default() });
    }
    ga
}
