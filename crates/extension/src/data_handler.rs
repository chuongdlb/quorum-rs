//! `extension/data_handler.go`: the extensions in progress are kept in `activeExtensions.json`
//! in the instance directory, so that they survive a restart.
//!
//! The file can have two formats (Go reads both, writes the first):
//!
//! 1. `{"psiContracts":{"psi1":{"<management contract address>":{...},...},...}}`
//! 2. (older versions, one private state) `{"<management contract address>":{...},...}`
//!
//! The old format is loaded under the `private` PSI. Rust writes the file byte for byte as Go's
//! `json.Marshal` does (sorted keys, no whitespace, the `<`, `>`, `&`, U+2028 and U+2029
//! characters of strings escaped).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quorum_common::Address;
use quorum_types::PrivateStateIdentifier;

use crate::types::ExtensionContract;

/// The file name of the data in the instance directory.
pub const EXTENSION_CONTRACT_DATA: &str = "activeExtensions.json";

/// Contracts being extended per PSI, per management contract address.
pub type PsiContracts = BTreeMap<PrivateStateIdentifier, BTreeMap<Address, ExtensionContract>>;

/// Go `DataHandler`.
pub trait DataHandler: Send + Sync {
    fn load(&self) -> Result<PsiContracts, String>;
    fn save(&self, extension_contracts: &PsiContracts) -> Result<(), String>;
}

/// Go `JsonFileDataHandler`.
pub struct JsonFileDataHandler {
    save_file: PathBuf,
}

impl JsonFileDataHandler {
    /// `NewJsonFileDataHandler(dataDirectory)`.
    pub fn new(data_directory: impl AsRef<Path>) -> JsonFileDataHandler {
        JsonFileDataHandler { save_file: data_directory.as_ref().join(EXTENSION_CONTRACT_DATA) }
    }
}

fn empty() -> PsiContracts {
    let mut m = PsiContracts::new();
    m.insert(PrivateStateIdentifier::default_psi(), BTreeMap::new());
    m
}

impl DataHandler for JsonFileDataHandler {
    /// Go `Load`. Like Go, a file that does not exist gives an empty set under the default PSI
    /// (any other `stat` error goes on to the read), and the errors of the contents below the
    /// top level object are ignored (the entries that do not parse are dropped).
    fn load(&self) -> Result<PsiContracts, String> {
        if let Err(e) = std::fs::metadata(&self.save_file) {
            if e.kind() == std::io::ErrorKind::NotFound {
                return Ok(empty());
            }
        }
        let blob = std::fs::read(&self.save_file).map_err(|e| e.to_string())?;
        let untyped: serde_json::Value = serde_json::from_slice(&blob).map_err(|e| e.to_string())?;
        let obj = match untyped {
            serde_json::Value::Object(o) => o,
            serde_json::Value::Null => serde_json::Map::new(),
            other => return Err(format!("json: cannot unmarshal {} into Go value of type map[string]json.RawMessage", kind(&other))),
        };
        if let Some(psi_contracts) = obj.get("psiContracts") {
            let mut out = PsiContracts::new();
            if let serde_json::Value::Object(psis) = psi_contracts {
                for (psi, contracts) in psis {
                    let mut m = BTreeMap::new();
                    if let serde_json::Value::Object(cs) = contracts {
                        for (addr, c) in cs {
                            if let Some(a) = strict_address(addr) {
                                if let Ok(c) = serde_json::from_value::<ExtensionContract>(c.clone()) {
                                    m.insert(a, c);
                                }
                            }
                        }
                    }
                    out.insert(PrivateStateIdentifier(psi.clone()), m);
                }
            }
            return Ok(out);
        }
        let mut current = BTreeMap::new();
        for (key, val) in &obj {
            let ext: ExtensionContract = serde_json::from_value(val.clone()).unwrap_or_default();
            current.insert(Address::from_hex(key), ext);
        }
        let mut out = PsiContracts::new();
        out.insert(PrivateStateIdentifier::default_psi(), current);
        Ok(out)
    }

    /// Go `Save`: the whole map under the `psiContracts` key.
    fn save(&self, extension_contracts: &PsiContracts) -> Result<(), String> {
        let output = marshal(extension_contracts);
        std::fs::write(&self.save_file, output).map_err(|e| {
            log::error!("Couldn't save outstanding extension contract details");
            e.to_string()
        })
    }
}

fn kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Array(_) => "array",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::Bool(_) => "bool",
        _ => "object",
    }
}

/// `common.Address.UnmarshalText`: exactly 40 hex digits with an optional `0x`.
fn strict_address(s: &str) -> Option<Address> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if h.len() != 40 {
        return None;
    }
    let b = hex::decode(h).ok()?;
    Some(Address::from_slice(&b))
}

/// `json.Marshal(map[string]interface{}{"psiContracts": contracts})`.
pub fn marshal(contracts: &PsiContracts) -> String {
    let mut out = String::from("{\"psiContracts\":{");
    for (i, (psi, cs)) in contracts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(&psi.0).expect("string"));
        out.push_str(":{");
        for (j, (addr, c)) in cs.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&format!("\"{}\":", addr.to_hex()));
            out.push_str(&serde_json::to_string(c).expect("extension contract"));
        }
        out.push('}');
    }
    out.push_str("}}");
    // Go escapes <, >, & and the line separators in every string; they can only be in strings
    out.replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}
