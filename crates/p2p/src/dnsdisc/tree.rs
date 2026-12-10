//! Go `p2p/dnsdisc/tree.go`: the merkle tree of node records.

use super::base32;
use super::error::Error;
use crate::enode::Node;
use crate::enr::IdentityScheme;
use quorum_common::base64::RAW_URL as B64;
use quorum_crypto::{self as crypto, PrivateKey, PublicKey};
use std::collections::HashMap;

/// Go `Tree`: a merkle tree of node records.
#[derive(Clone)]
pub struct Tree {
    pub(crate) root: Option<RootEntry>,
    pub(crate) entries: HashMap<String, Entry>,
}

impl Tree {
    pub(crate) fn empty() -> Tree {
        Tree { root: None, entries: HashMap::new() }
    }

    fn root_ref(&self) -> &RootEntry {
        self.root.as_ref().expect("tree has no root")
    }

    /// Go `Sign`: signs the tree with the given private key and sets the sequence number.
    pub fn sign(&mut self, key: &PrivateKey, domain: &str) -> Result<String, Error> {
        let mut root = self.root_ref().clone();
        let sig = crypto::sign(&root.sig_hash(), key).map_err(|e| Error::Other(e.to_string()))?;
        root.sig = sig.to_vec();
        self.root = Some(root);
        let link = LinkEntry::new(domain, &key.public_key());
        Ok(link.to_string())
    }

    /// Go `SetSignature`: verifies the given signature and assigns it as the tree's current
    /// signature if valid.
    pub fn set_signature(&mut self, pubkey: &PublicKey, signature: &str) -> Result<(), Error> {
        let sig = match B64.decode(signature.as_bytes()) {
            Ok(s) if s.len() == crypto::SIGNATURE_LENGTH => s,
            _ => return Err(Error::InvalidSig),
        };
        let mut root = self.root_ref().clone();
        root.sig = sig;
        if !root.verify_signature(pubkey) {
            return Err(Error::InvalidSig);
        }
        self.root = Some(root);
        Ok(())
    }

    /// Go `Seq`.
    pub fn seq(&self) -> u64 {
        self.root_ref().seq
    }

    /// Go `Signature`.
    pub fn signature(&self) -> String {
        B64.encode(&self.root_ref().sig)
    }

    /// Go `ToTXT`: returns all DNS TXT records required for the tree.
    pub fn to_txt(&self, domain: &str) -> HashMap<String, String> {
        let mut records = HashMap::new();
        records.insert(domain.to_string(), self.root_ref().to_string());
        for e in self.entries.values() {
            let mut sd = subdomain(e);
            if !domain.is_empty() {
                sd = format!("{sd}.{domain}");
            }
            records.insert(sd, e.to_string());
        }
        records
    }

    /// Go `Links`: returns all links contained in the tree.
    pub fn links(&self) -> Vec<String> {
        self.entries
            .values()
            .filter_map(|e| match e {
                Entry::Link(le) => Some(le.to_string()),
                _ => None,
            })
            .collect()
    }

    /// Go `Nodes`: returns all nodes contained in the tree.
    pub fn nodes(&self) -> Vec<Node> {
        self.entries
            .values()
            .filter_map(|e| match e {
                Entry::Enr(ee) => Some(ee.node.clone()),
                _ => None,
            })
            .collect()
    }

    fn build(&mut self, mut entries: Vec<Entry>) -> Entry {
        if entries.len() == 1 {
            return entries.pop().unwrap();
        }
        if entries.len() <= MAX_CHILDREN {
            let mut hashes = Vec::with_capacity(entries.len());
            for e in entries {
                let h = subdomain(&e);
                self.entries.insert(h.clone(), e);
                hashes.push(h);
            }
            return Entry::Branch(BranchEntry { children: hashes });
        }
        let mut subtrees = vec![];
        while !entries.is_empty() {
            let n = MAX_CHILDREN.min(entries.len());
            let rest = entries.split_off(n);
            let sub = self.build(entries);
            entries = rest;
            self.entries.insert(subdomain(&sub), sub.clone());
            subtrees.push(sub);
        }
        self.build(subtrees)
    }
}

// We want to keep the UDP size below 512 bytes (see the Go comment): `hashAbbrevSize` is the
// size of an encoded hash plus comma, `maxChildren` is 13.
const HASH_ABBREV_SIZE: usize = 1 + 16 * 13 / 8;
pub(crate) const MAX_CHILDREN: usize = 370 / HASH_ABBREV_SIZE;
pub(crate) const MIN_HASH_LENGTH: usize = 12;

/// Go `MakeTree`: creates a tree containing the given nodes and links.
pub fn make_tree(seq: u64, nodes: &[Node], links: &[String]) -> Result<Tree, Error> {
    // Sort records by ID and ensure all nodes have a valid record.
    let mut records: Vec<Node> = nodes.to_vec();
    sort_by_id(&mut records);
    for n in &records {
        if n.record().signature().map_or(true, |s| s.is_empty()) {
            return Err(Error::Other(format!("can't add node {}: unsigned node record", n.id())));
        }
    }

    // Create the leaf list.
    let enr_entries: Vec<Entry> = records.into_iter().map(|node| Entry::Enr(EnrEntry { node })).collect();
    let mut link_entries = Vec::with_capacity(links.len());
    for l in links {
        link_entries.push(Entry::Link(parse_link(l)?));
    }

    // Create intermediate nodes.
    let mut t = Tree::empty();
    let eroot = t.build(enr_entries);
    t.entries.insert(subdomain(&eroot), eroot.clone());
    let lroot = t.build(link_entries);
    t.entries.insert(subdomain(&lroot), lroot.clone());
    t.root = Some(RootEntry { seq, eroot: subdomain(&eroot), lroot: subdomain(&lroot), sig: vec![] });
    Ok(t)
}

/// Go `sortByID`.
pub fn sort_by_id(nodes: &mut [Node]) {
    nodes.sort_by(|a, b| a.id().bytes().cmp(b.id().bytes()));
}

/// Go `entry`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    Branch(BranchEntry),
    Enr(EnrEntry),
    Link(LinkEntry),
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Entry::Branch(e) => e.fmt(f),
            Entry::Enr(e) => e.fmt(f),
            Entry::Link(e) => e.fmt(f),
        }
    }
}

/// Go `rootEntry`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RootEntry {
    pub eroot: String,
    pub lroot: String,
    pub seq: u64,
    pub sig: Vec<u8>,
}

/// Go `branchEntry`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BranchEntry {
    pub children: Vec<String>,
}

/// Go `enrEntry`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EnrEntry {
    pub node: Node,
}

/// Go `linkEntry`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinkEntry {
    pub str: String,
    pub domain: String,
    pub pubkey: PublicKey,
}

// Entry Encoding

const ROOT_PREFIX: &str = "enrtree-root:v1";
pub(crate) const LINK_PREFIX: &str = "enrtree://";
const BRANCH_PREFIX: &str = "enrtree-branch:";
const ENR_PREFIX: &str = "enr:";

/// Go `subdomain`.
pub(crate) fn subdomain(e: &Entry) -> String {
    let h = quorum_common::keccak256(e.to_string().as_bytes());
    base32::encode(&h.0[..16])
}

impl std::fmt::Display for RootEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} e={} l={} seq={} sig={}", ROOT_PREFIX, self.eroot, self.lroot, self.seq, B64.encode(&self.sig))
    }
}

impl RootEntry {
    pub(crate) fn sig_hash(&self) -> [u8; 32] {
        let s = format!("{} e={} l={} seq={}", ROOT_PREFIX, self.eroot, self.lroot, self.seq);
        quorum_common::keccak256(s.as_bytes()).0
    }

    pub(crate) fn verify_signature(&self, pubkey: &PublicKey) -> bool {
        if self.sig.len() < crypto::RECOVERY_ID_OFFSET {
            return false;
        }
        let sig = &self.sig[..crypto::RECOVERY_ID_OFFSET]; // remove recovery id
        let enckey = pubkey.to_uncompressed();
        crypto::verify_signature(&enckey, &self.sig_hash(), sig)
    }
}

impl std::fmt::Display for BranchEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", BRANCH_PREFIX, self.children.join(","))
    }
}

impl std::fmt::Display for EnrEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.node)
    }
}

impl std::fmt::Display for LinkEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", LINK_PREFIX, self.str)
    }
}

impl LinkEntry {
    /// Go `newLinkEntry`.
    pub(crate) fn new(domain: &str, pubkey: &PublicKey) -> LinkEntry {
        let key = base32::encode(&crypto::compress_pubkey(pubkey));
        let str = format!("{key}@{domain}");
        LinkEntry { str, domain: domain.to_string(), pubkey: pubkey.clone() }
    }
}

// Entry Parsing

/// Go `parseEntry`.
pub(crate) fn parse_entry(e: &str, valid_schemes: &dyn IdentityScheme) -> Result<Entry, Error> {
    if e.starts_with(LINK_PREFIX) {
        parse_link(e).map(Entry::Link)
    } else if e.starts_with(BRANCH_PREFIX) {
        parse_branch(e).map(Entry::Branch)
    } else if e.starts_with(ENR_PREFIX) {
        parse_enr(e, valid_schemes).map(Entry::Enr)
    } else {
        Err(Error::UnknownEntry)
    }
}

/// A minimal port of the `fmt.Sscanf` behaviour needed by [`parse_root`]: literal text must
/// match, a space in the format needs at least one space in the input (unless the input is
/// exhausted), and `%s`/`%d` skip leading spaces then read a token.
struct Scanner<'a> {
    s: &'a str,
}

impl<'a> Scanner<'a> {
    fn literal(&mut self, lit: &str) -> bool {
        match self.s.strip_prefix(lit) {
            Some(rest) => {
                self.s = rest;
                true
            }
            None => false,
        }
    }

    /// A run of spaces in the format.
    fn space(&mut self) -> bool {
        if self.s.is_empty() {
            return true;
        }
        let mut chars = self.s.char_indices();
        let mut saw = false;
        let mut end = self.s.len();
        for (i, c) in &mut chars {
            if c == '\n' {
                return false;
            }
            if c.is_whitespace() {
                saw = true;
            } else {
                end = i;
                break;
            }
        }
        if !saw {
            return false;
        }
        self.s = &self.s[end..];
        true
    }

    fn skip_space(&mut self) -> bool {
        let t = self.s.trim_start_matches(|c: char| c.is_whitespace() && c != '\n');
        if t.starts_with('\n') {
            return false;
        }
        self.s = t;
        true
    }

    /// `%s`
    fn string(&mut self) -> Option<String> {
        if !self.skip_space() || self.s.is_empty() {
            return None;
        }
        let end = self.s.find(|c: char| c.is_whitespace()).unwrap_or(self.s.len());
        let (tok, rest) = self.s.split_at(end);
        self.s = rest;
        Some(tok.to_string())
    }

    /// `%d` into a `uint`
    fn uint(&mut self) -> Option<u64> {
        if !self.skip_space() || self.s.is_empty() {
            return None;
        }
        let end = self.s.find(|c: char| !c.is_ascii_digit()).unwrap_or(self.s.len());
        if end == 0 {
            return None;
        }
        let (tok, rest) = self.s.split_at(end);
        let v = tok.parse::<u64>().ok()?;
        self.s = rest;
        Some(v)
    }
}

/// Go `parseRoot`.
pub(crate) fn parse_root(e: &str) -> Result<RootEntry, Error> {
    let syntax = || Error::entry("root", Error::Syntax);
    let mut sc = Scanner { s: e };
    let scanned = (|| {
        if !sc.literal(ROOT_PREFIX) || !sc.space() || !sc.literal("e=") {
            return None;
        }
        let eroot = sc.string()?;
        if !sc.space() || !sc.literal("l=") {
            return None;
        }
        let lroot = sc.string()?;
        if !sc.space() || !sc.literal("seq=") {
            return None;
        }
        let seq = sc.uint()?;
        if !sc.space() || !sc.literal("sig=") {
            return None;
        }
        let sig = sc.string()?;
        Some((eroot, lroot, seq, sig))
    })();
    let Some((eroot, lroot, seq, sig)) = scanned else { return Err(syntax()) };
    if !is_valid_hash(&eroot) || !is_valid_hash(&lroot) {
        return Err(Error::entry("root", Error::InvalidChild));
    }
    match B64.decode(sig.as_bytes()) {
        Ok(sigb) if sigb.len() == crypto::SIGNATURE_LENGTH => Ok(RootEntry { eroot, lroot, seq, sig: sigb }),
        _ => Err(Error::entry("root", Error::InvalidSig)),
    }
}

/// Go `parseLink`.
pub(crate) fn parse_link(e: &str) -> Result<LinkEntry, Error> {
    let Some(rest) = e.strip_prefix(LINK_PREFIX) else {
        return Err(Error::Other("wrong/missing scheme 'enrtree' in URL".into()));
    };
    let Some(pos) = rest.find('@') else {
        return Err(Error::entry("link", Error::NoPubkey));
    };
    let (keystring, domain) = (&rest[..pos], &rest[pos + 1..]);
    let keybytes = base32::decode(keystring).map_err(|_| Error::entry("link", Error::BadPubkey))?;
    let key = crypto::decompress_pubkey(&keybytes).map_err(|_| Error::entry("link", Error::BadPubkey))?;
    Ok(LinkEntry { str: rest.to_string(), domain: domain.to_string(), pubkey: key })
}

fn parse_branch(e: &str) -> Result<BranchEntry, Error> {
    let e = &e[BRANCH_PREFIX.len()..];
    if e.is_empty() {
        return Ok(BranchEntry::default()); // empty entry is OK
    }
    let mut hashes = Vec::with_capacity(e.matches(',').count());
    for c in e.split(',') {
        if !is_valid_hash(c) {
            return Err(Error::entry("branch", Error::InvalidChild));
        }
        hashes.push(c.to_string());
    }
    Ok(BranchEntry { children: hashes })
}

fn parse_enr(e: &str, valid_schemes: &dyn IdentityScheme) -> Result<EnrEntry, Error> {
    let e = &e[ENR_PREFIX.len()..];
    let enc = B64.decode(e.as_bytes()).map_err(|_| Error::entry("enr", Error::InvalidEnr))?;
    let rec = crate::enr::Record::decode(&enc).map_err(|err| Error::entry("enr", Error::Other(err.to_string())))?;
    let n = Node::new(valid_schemes, &rec).map_err(|err| Error::entry("enr", Error::Other(err.to_string())))?;
    Ok(EnrEntry { node: n })
}

/// Go `isValidHash`.
pub(crate) fn is_valid_hash(s: &str) -> bool {
    let dlen = base32::decoded_len(s.len());
    if dlen < MIN_HASH_LENGTH || dlen > 32 || s.contains(['\n', '\r']) {
        return false;
    }
    base32::decode(s).is_ok()
}

/// Go `truncateHash`: truncates the given base32 hash string to the minimum acceptable length.
pub(crate) fn truncate_hash(hash: &str) -> String {
    let max_len = base32::encoded_len(MIN_HASH_LENGTH);
    if hash.len() < max_len {
        panic!("dnsdisc: hash {hash:?} is too short");
    }
    hash[..max_len].to_string()
}

/// Go `ParseURL`: parses an enrtree:// URL and returns its components.
pub fn parse_url(url: &str) -> Result<(String, PublicKey), Error> {
    let le = parse_link(url)?;
    Ok((le.domain, le.pubkey))
}
