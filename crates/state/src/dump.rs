//! Port of `core/state/dump.go`. The JSON produced is byte-identical to Go's
//! `json.MarshalIndent(dump, "", "    ")` / `json.Encoder.Encode`.

use crate::account::Account;
use crate::state_object::StateObject;
use crate::statedb::StateDb;
use quorum_common::{Address, Hash};
use quorum_trie::Iterator as TrieIterator;
use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};

/// DumpCollector interface which the state trie calls during iteration
pub trait DumpCollector {
    /// OnRoot is called with the state root
    fn on_root(&mut self, root: Hash);
    /// OnAccount is called once for each account in the trie
    fn on_account(&mut self, addr: Address, account: DumpAccount);
}

/// DumpAccount represents an account in the state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DumpAccount {
    pub balance: String,
    pub nonce: u64,
    pub root: String,
    pub code_hash: String,
    pub code: String,
    pub storage: Option<HashMap<Hash, String>>,
    /// Address only present in iterative (line-by-line) mode
    pub address: Option<Address>,
    /// If we don't have address, we can output the key
    pub secure_key: Vec<u8>,
}

fn addr_key(a: &Address) -> String {
    format!("0x{}", hex::encode(a.0))
}

impl Serialize for DumpAccount {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let mut n = 4;
        if !self.code.is_empty() {
            n += 1;
        }
        if self.storage.as_ref().map_or(false, |s| !s.is_empty()) {
            n += 1;
        }
        if self.address.is_some() {
            n += 1;
        }
        if !self.secure_key.is_empty() {
            n += 1;
        }
        let mut st = ser.serialize_struct("DumpAccount", n)?;
        st.serialize_field("balance", &self.balance)?;
        st.serialize_field("nonce", &self.nonce)?;
        st.serialize_field("root", &self.root)?;
        st.serialize_field("codeHash", &self.code_hash)?;
        if !self.code.is_empty() {
            st.serialize_field("code", &self.code)?;
        }
        if let Some(s) = &self.storage {
            if !s.is_empty() {
                let m: BTreeMap<String, &String> = s.iter().map(|(k, v)| (format!("0x{}", hex::encode(k.0)), v)).collect();
                st.serialize_field("storage", &m)?;
            }
        }
        if let Some(a) = &self.address {
            st.serialize_field("address", &addr_key(a))?;
        }
        if !self.secure_key.is_empty() {
            st.serialize_field("key", &format!("0x{}", hex::encode(&self.secure_key)))?;
        }
        st.end()
    }
}

fn ser_accounts<S: Serializer>(accts: &HashMap<Address, DumpAccount>, ser: S) -> Result<S::Ok, S::Error> {
    let m: BTreeMap<String, &DumpAccount> = accts.iter().map(|(k, v)| (addr_key(k), v)).collect();
    let mut mm = ser.serialize_map(Some(m.len()))?;
    for (k, v) in m {
        mm.serialize_entry(&k, v)?;
    }
    mm.end()
}

/// Dump represents the full dump in a collected format, as one large map.
#[derive(Clone, Debug, Default)]
pub struct Dump {
    pub root: String,
    pub accounts: HashMap<Address, DumpAccount>,
}

impl Serialize for Dump {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        struct A<'a>(&'a HashMap<Address, DumpAccount>);
        impl Serialize for A<'_> {
            fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                ser_accounts(self.0, ser)
            }
        }
        let mut st = ser.serialize_struct("Dump", 2)?;
        st.serialize_field("root", &self.root)?;
        st.serialize_field("accounts", &A(&self.accounts))?;
        st.end()
    }
}

impl DumpCollector for Dump {
    fn on_root(&mut self, root: Hash) {
        self.root = hex::encode(root.0);
    }
    fn on_account(&mut self, addr: Address, account: DumpAccount) {
        self.accounts.insert(addr, account);
    }
}

/// IteratorDump is an implementation for iterating over data.
#[derive(Clone, Debug, Default)]
pub struct IteratorDump {
    pub root: String,
    pub accounts: HashMap<Address, DumpAccount>,
    /// None if no more accounts
    pub next: Option<Vec<u8>>,
}

impl Serialize for IteratorDump {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        struct A<'a>(&'a HashMap<Address, DumpAccount>);
        impl Serialize for A<'_> {
            fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                ser_accounts(self.0, ser)
            }
        }
        let n = if self.next.as_ref().map_or(false, |n| !n.is_empty()) { 3 } else { 2 };
        let mut st = ser.serialize_struct("IteratorDump", n)?;
        st.serialize_field("root", &self.root)?;
        st.serialize_field("accounts", &A(&self.accounts))?;
        if let Some(nx) = &self.next {
            if !nx.is_empty() {
                st.serialize_field("next", &base64_std(nx))?;
            }
        }
        st.end()
    }
}

fn base64_std(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

impl DumpCollector for IteratorDump {
    fn on_root(&mut self, root: Hash) {
        self.root = hex::encode(root.0);
    }
    fn on_account(&mut self, addr: Address, account: DumpAccount) {
        self.accounts.insert(addr, account);
    }
}

/// iterativeDump is a DumpCollector-implementation which dumps output line-by-line iteratively.
pub struct IterativeDump<'a> {
    pub out: &'a mut dyn std::io::Write,
}

/// Go's `encoding/json` HTML escaping (`<`, `>`, `&`, U+2028, U+2029). Structural JSON never
/// contains these characters outside strings, so escaping the whole document is exact.
pub fn go_html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 1);
    for c in s.chars() {
        match c {
            '<' => o.push_str("\\u003c"),
            '>' => o.push_str("\\u003e"),
            '&' => o.push_str("\\u0026"),
            '\u{2028}' => o.push_str("\\u2028"),
            '\u{2029}' => o.push_str("\\u2029"),
            c => o.push(c),
        }
    }
    o
}

/// Go's `json.Encoder.Encode`: compact JSON followed by a newline (HTML-escaped).
pub fn go_json_line<T: Serialize>(v: &T) -> String {
    let s = serde_json::to_string(v).expect("serializable");
    let mut o = go_html_escape(&s);
    o.push('\n');
    o
}

impl DumpCollector for IterativeDump<'_> {
    fn on_account(&mut self, addr: Address, account: DumpAccount) {
        let mut d = DumpAccount {
            balance: account.balance,
            nonce: account.nonce,
            root: account.root,
            code_hash: account.code_hash,
            code: account.code,
            storage: account.storage,
            secure_key: account.secure_key,
            address: None,
        };
        if addr != Address::ZERO {
            d.address = Some(addr);
        }
        let _ = self.out.write_all(go_json_line(&d).as_bytes());
    }

    fn on_root(&mut self, root: Hash) {
        #[derive(Serialize)]
        struct R {
            root: String,
        }
        let _ = self.out.write_all(go_json_line(&R { root: format!("0x{}", hex::encode(root.0)) }).as_bytes());
    }
}

/// Go `json.MarshalIndent(v, "", indent)` (HTML-escaped).
pub fn go_json_indent_with<T: Serialize>(v: &T, indent: &[u8]) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(indent);
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    v.serialize(&mut ser).expect("serializable");
    go_html_escape(&String::from_utf8(buf).expect("utf8"))
}

/// Go `json.MarshalIndent(v, "", "    ")`.
pub fn go_json_indent<T: Serialize>(v: &T) -> String {
    go_json_indent_with(v, b"    ")
}

impl StateDb {
    pub fn dump_to_collector(
        &self,
        c: &mut dyn DumpCollector,
        exclude_code: bool,
        exclude_storage: bool,
        exclude_missing_preimages: bool,
        start: &[u8],
        max_results: usize,
    ) -> Option<Vec<u8>> {
        let mut s = self.inner.borrow_mut();
        let db = s.db.clone();
        let mut missing_preimages = 0;
        let root = s.trie.hash();
        c.on_root(root);

        let mut count = 0;
        let mut next_key = None;
        let mut it = TrieIterator::new(s.trie.node_iterator(start));
        while it.next() {
            let data: Account = quorum_rlp::decode(&it.value).expect("account RLP");
            let mut account = DumpAccount {
                balance: data.balance.to_string(),
                nonce: data.nonce,
                root: hex::encode(data.root.0),
                code_hash: hex::encode(&data.code_hash),
                ..Default::default()
            };
            let addr_bytes = s.trie.get_key(&it.key);
            let addr_bytes = match addr_bytes {
                Some(b) => b,
                None => {
                    // Preimage missing
                    missing_preimages += 1;
                    if exclude_missing_preimages {
                        continue;
                    }
                    account.secure_key = it.key.clone();
                    Vec::new()
                }
            };
            let addr = Address::from_slice(&addr_bytes);
            let mut obj = StateObject::new(addr, data);
            if !exclude_code {
                account.code = hex::encode(&**obj.code(&db));
            }
            if !exclude_storage {
                let mut storage = HashMap::new();
                let mut sit = TrieIterator::new(obj.get_trie(&db).node_iterator(&[]));
                while sit.next() {
                    let content = match quorum_rlp::split(&sit.value) {
                        Ok((_, content, _)) => content.to_vec(),
                        Err(e) => {
                            eprintln!("ERROR Failed to decode the value returned by iterator error={}", e);
                            continue;
                        }
                    };
                    let k = s.trie.get_key(&sit.key).unwrap_or_default();
                    storage.insert(Hash::from_slice(&k), hex::encode(content));
                }
                account.storage = Some(storage);
            }
            c.on_account(addr, account);
            count += 1;
            if max_results > 0 && count >= max_results {
                if it.next() {
                    next_key = Some(it.key.clone());
                }
                break;
            }
        }
        if missing_preimages > 0 {
            eprintln!("WARN Dump incomplete due to missing preimages missing={}", missing_preimages);
        }
        next_key
    }

    /// RawDump returns the entire state an a single large object
    pub fn raw_dump(&self, exclude_code: bool, exclude_storage: bool, exclude_missing_preimages: bool) -> Dump {
        let mut dump = Dump::default();
        self.dump_to_collector(&mut dump, exclude_code, exclude_storage, exclude_missing_preimages, &[], 0);
        dump
    }

    /// Dump returns a JSON string representing the entire state as a single json-object
    pub fn dump(&self, exclude_code: bool, exclude_storage: bool, exclude_missing_preimages: bool) -> Vec<u8> {
        let dump = self.raw_dump(exclude_code, exclude_storage, exclude_missing_preimages);
        go_json_indent(&dump).into_bytes()
    }

    pub fn dump_address(&self, address: &Address) -> (DumpAccount, bool) {
        if !self.exist(address) {
            return (DumpAccount::default(), false);
        }
        let mut s = self.inner.borrow_mut();
        let db = s.db.clone();
        let obj = s.state_objects.get_mut(address).unwrap();
        let mut account = DumpAccount {
            balance: obj.data.balance.to_string(),
            nonce: obj.data.nonce,
            root: hex::encode(obj.data.root.0),
            code_hash: hex::encode(&obj.data.code_hash),
            code: hex::encode(&**obj.code(&db)),
            storage: Some(HashMap::new()),
            ..Default::default()
        };
        let mut no_data_issue = true;
        let mut entries = Vec::new();
        let mut sit = TrieIterator::new(obj.get_trie(&db).node_iterator(&[]));
        while sit.next() {
            match quorum_rlp::split(&sit.value) {
                Ok((_, content, _)) => entries.push((sit.key.clone(), hex::encode(content))),
                Err(e) => {
                    no_data_issue = false;
                    eprintln!("ERROR Failed to decode the value returned by iterator error={}", e);
                    break;
                }
            }
        }
        for (k, v) in entries {
            let key = s.trie.get_key(&k).unwrap_or_default();
            account.storage.as_mut().unwrap().insert(Hash::from_slice(&key), v);
        }
        (account, no_data_issue)
    }

    /// IterativeDump dumps out accounts as json-objects, delimited by linebreaks
    pub fn iterative_dump(&self, exclude_code: bool, exclude_storage: bool, exclude_missing_preimages: bool, out: &mut dyn std::io::Write) {
        let mut c = IterativeDump { out };
        self.dump_to_collector(&mut c, exclude_code, exclude_storage, exclude_missing_preimages, &[], 0);
    }

    /// IteratorDump dumps out a batch of accounts starts with the given start key
    pub fn iterator_dump(
        &self,
        exclude_code: bool,
        exclude_storage: bool,
        exclude_missing_preimages: bool,
        start: &[u8],
        max_results: usize,
    ) -> IteratorDump {
        let mut it = IteratorDump::default();
        let next = self.dump_to_collector(&mut it, exclude_code, exclude_storage, exclude_missing_preimages, start, max_results);
        it.next = next;
        it
    }
}
