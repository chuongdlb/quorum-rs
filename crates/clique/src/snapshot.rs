//! Port of `consensus/clique/snapshot.go`: the authorization voting state at a given block.
//!
//! The persisted form (`clique-<hash>` entries of the chain database) is Go's
//! `encoding/json` output of the `Snapshot` struct, reproduced byte for byte by
//! [`Snapshot::to_json`]: fields in declaration order, map keys sorted by their text, `null`
//! for a nil `Votes` slice and `[]` for an empty non-nil one.

use crate::{
    ecrecover, err_invalid_vote, err_invalid_voting_chain, err_recently_signed, err_unauthorized_signer, header_number,
    SigCache, NONCE_AUTH_VOTE, NONCE_DROP_VOTE,
};
use quorum_common::{Address, Hash};
use quorum_consensus::Error;
use quorum_ethdb::{KeyValueReader, KeyValueWriter};
use quorum_params::CliqueConfig;
use quorum_types::Header;
use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Go `Vote`: a single vote that an authorized signer cast to authorize or deauthorize a
/// signer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    /// Authorized signer that cast this vote
    pub signer: Address,
    /// Block number the vote was cast in (expire old votes)
    pub block: u64,
    /// Account being voted on to change its authorization
    pub address: Address,
    /// Whether to authorize or deauthorize the voted account
    pub authorize: bool,
}

/// Go `Tally`: a simple vote tally to keep the current score of votes. Votes that go against
/// the proposal aren't counted since it's equivalent to not voting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tally {
    /// Whether the vote is about authorizing or kicking someone
    pub authorize: bool,
    /// Number of votes until now wanting to pass the proposal
    pub votes: i64,
}

/// Go `Snapshot`: the state of the authorization voting at a given point in time.
#[derive(Clone)]
pub struct Snapshot {
    /// Consensus engine parameters to fine tune behavior
    config: CliqueConfig,
    /// Cache of recent block signatures to speed up ecrecover
    sigcache: Arc<SigCache>,
    /// Block number where the snapshot was created
    pub number: u64,
    /// Block hash where the snapshot was created
    pub hash: Hash,
    /// Set of authorized signers at this moment
    pub signers: BTreeSet<Address>,
    /// Set of recent signers for spam protections
    pub recents: BTreeMap<u64, Address>,
    /// List of votes cast in chronological order. `None` is Go's nil slice (marshals as
    /// `null`), `Some(empty)` the empty non-nil one (`[]`).
    votes: Option<Vec<Vote>>,
    /// Current vote tally to avoid recalculating
    pub tally: BTreeMap<Address, Tally>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("number", &self.number)
            .field("hash", &self.hash)
            .field("signers", &self.signers)
            .field("recents", &self.recents)
            .field("votes", &self.votes)
            .field("tally", &self.tally)
            .finish()
    }
}

impl Snapshot {
    /// Go `newSnapshot`: creates a new snapshot with the specified startup parameters. This
    /// method does not initialize the set of recent signers, so only ever use it for the
    /// genesis block.
    pub fn new(config: CliqueConfig, sigcache: Arc<SigCache>, number: u64, hash: Hash, signers: &[Address]) -> Snapshot {
        Snapshot {
            config,
            sigcache,
            number,
            hash,
            signers: signers.iter().copied().collect(),
            recents: BTreeMap::new(),
            votes: None,
            tally: BTreeMap::new(),
        }
    }

    /// The votes cast, in chronological order.
    pub fn votes(&self) -> &[Vote] {
        self.votes.as_deref().unwrap_or(&[])
    }

    /// Go `loadSnapshot`: loads an existing snapshot from the database.
    pub fn load(
        config: CliqueConfig,
        sigcache: Arc<SigCache>,
        db: &dyn KeyValueReader,
        hash: &Hash,
    ) -> Result<Snapshot, Error> {
        let blob = db.get(&db_key(hash)).map_err(Error::other)?;
        let mut snap = Snapshot::from_json(&blob).map_err(Error::msg)?;
        snap.config = config;
        snap.sigcache = sigcache;
        Ok(snap)
    }

    /// Go `store`: inserts the snapshot into the database.
    pub fn store(&self, db: &dyn KeyValueWriter) -> Result<(), Error> {
        db.put(&db_key(&self.hash), &self.to_json()).map_err(Error::other)
    }

    /// Go `copy`: creates a deep copy of the snapshot, though not the individual votes.
    fn copy(&self) -> Snapshot {
        Snapshot {
            config: self.config.clone(),
            sigcache: self.sigcache.clone(),
            number: self.number,
            hash: self.hash,
            signers: self.signers.clone(),
            recents: self.recents.clone(),
            // `make([]*Vote, len(s.Votes))`: never nil
            votes: Some(self.votes().to_vec()),
            tally: self.tally.clone(),
        }
    }

    /// Go `validVote`: returns whether it makes sense to cast the specified vote in the given
    /// snapshot context (e.g. don't try to add an already authorized signer).
    pub fn valid_vote(&self, address: &Address, authorize: bool) -> bool {
        let signer = self.signers.contains(address);
        (signer && !authorize) || (!signer && authorize)
    }

    /// Go `cast`: adds a new vote into the tally.
    fn cast(&mut self, address: Address, authorize: bool) -> bool {
        // Ensure the vote is meaningful
        if !self.valid_vote(&address, authorize) {
            return false;
        }
        // Cast the vote into an existing or new tally
        match self.tally.get_mut(&address) {
            Some(old) => old.votes += 1,
            None => {
                self.tally.insert(address, Tally { authorize, votes: 1 });
            }
        }
        true
    }

    /// Go `uncast`: removes a previously cast vote from the tally.
    fn uncast(&mut self, address: &Address, authorize: bool) -> bool {
        // If there's no tally, it's a dangling vote, just drop
        let Some(tally) = self.tally.get_mut(address) else {
            return false;
        };
        // Ensure we only revert counted votes
        if tally.authorize != authorize {
            return false;
        }
        // Otherwise revert the vote
        if tally.votes > 1 {
            tally.votes -= 1;
        } else {
            self.tally.remove(address);
        }
        true
    }

    /// Go `apply`: creates a new authorization snapshot by applying the given headers to the
    /// original one.
    pub fn apply(self: &Arc<Snapshot>, headers: &[Arc<Header>]) -> Result<Arc<Snapshot>, Error> {
        // Allow passing in no headers for cleaner code
        if headers.is_empty() {
            return Ok(self.clone());
        }
        // Sanity check that the headers can be applied
        for i in 0..headers.len() - 1 {
            if header_number(&headers[i + 1]) != header_number(&headers[i]).wrapping_add(1) {
                return Err(err_invalid_voting_chain());
            }
        }
        if header_number(&headers[0]) != self.number.wrapping_add(1) {
            return Err(err_invalid_voting_chain());
        }
        // Iterate through the headers and create a new snapshot
        let mut snap = self.copy();

        let start = Instant::now();
        let mut logged = Instant::now();
        for (i, header) in headers.iter().enumerate() {
            // Remove any votes on checkpoint blocks
            let number = header_number(header);
            if number % self.config.epoch == 0 {
                snap.votes = None;
                snap.tally.clear();
            }
            // Delete the oldest signer from the recent list to allow it signing again
            let limit = (snap.signers.len() / 2 + 1) as u64;
            if number >= limit {
                snap.recents.remove(&(number - limit));
            }
            // Resolve the authorization key and check against signers
            let signer = ecrecover(header, &self.sigcache)?;
            if !snap.signers.contains(&signer) {
                return Err(err_unauthorized_signer());
            }
            if snap.recents.values().any(|recent| *recent == signer) {
                return Err(err_recently_signed());
            }
            snap.recents.insert(number, signer);

            // Header authorized, discard any previous votes from the signer
            let previous = snap
                .votes()
                .iter()
                .position(|vote| vote.signer == signer && vote.address == header.coinbase);
            if let Some(idx) = previous {
                // Uncast the vote from the cached tally
                let vote = snap.votes.as_mut().unwrap().remove(idx);
                snap.uncast(&vote.address, vote.authorize);
                // (only one vote allowed)
            }
            // Tally up the new vote from the signer
            let authorize = if header.nonce.0 == NONCE_AUTH_VOTE {
                true
            } else if header.nonce.0 == NONCE_DROP_VOTE {
                false
            } else {
                return Err(err_invalid_vote());
            };
            if snap.cast(header.coinbase, authorize) {
                snap.votes.get_or_insert_with(Vec::new).push(Vote {
                    signer,
                    block: number,
                    address: header.coinbase,
                    authorize,
                });
            }
            // If the vote passed, update the list of signers
            let tally = snap.tally.get(&header.coinbase).copied().unwrap_or(Tally { authorize: false, votes: 0 });
            if tally.votes > (snap.signers.len() / 2) as i64 {
                if tally.authorize {
                    snap.signers.insert(header.coinbase);
                } else {
                    snap.signers.remove(&header.coinbase);

                    // Signer list shrunk, delete any leftover recent caches
                    let limit = (snap.signers.len() / 2 + 1) as u64;
                    if number >= limit {
                        snap.recents.remove(&(number - limit));
                    }
                    // Discard any previous votes the deauthorized signer cast
                    let mut i = 0;
                    while i < snap.votes().len() {
                        if snap.votes()[i].signer == header.coinbase {
                            // Uncast the vote from the cached tally
                            let vote = snap.votes.as_mut().unwrap().remove(i);
                            snap.uncast(&vote.address, vote.authorize);
                            continue; // (the next vote now sits at i)
                        }
                        i += 1;
                    }
                }
                // Discard any previous votes around the just changed account
                if let Some(votes) = snap.votes.as_mut() {
                    votes.retain(|v| v.address != header.coinbase);
                }
                snap.tally.remove(&header.coinbase);
            }
            // If we're taking too much time (ecrecover), notify the user once a while
            if logged.elapsed() > Duration::from_secs(8) {
                log::info!("Reconstructing voting history processed={} total={} elapsed={:?}", i, headers.len(), start.elapsed());
                logged = Instant::now();
            }
        }
        if start.elapsed() > Duration::from_secs(8) {
            log::info!("Reconstructed voting history processed={} elapsed={:?}", headers.len(), start.elapsed());
        }
        snap.number += headers.len() as u64;
        snap.hash = headers[headers.len() - 1].hash();

        Ok(Arc::new(snap))
    }

    /// Go `signers`: retrieves the list of authorized signers in ascending order.
    pub fn signers(&self) -> Vec<Address> {
        // (BTreeSet iterates in byte order, which is Go's `bytes.Compare` sort)
        self.signers.iter().copied().collect()
    }

    /// Go `inturn`: returns if a signer at a given block height is in-turn or not.
    pub fn inturn(&self, number: u64, signer: &Address) -> bool {
        let signers = self.signers();
        let mut offset = 0usize;
        while offset < signers.len() && signers[offset] != *signer {
            offset += 1;
        }
        // (a zero-length signer set is Go's integer divide by zero panic)
        (number % signers.len() as u64) == offset as u64
    }

    /// The Go `json.Marshal(snap)` encoding (what `store` writes and the RPC API returns).
    pub fn to_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(256 + self.signers.len() * 48 + self.recents.len() * 56);
        out.push_str("{\"number\":");
        out.push_str(&self.number.to_string());
        out.push_str(",\"hash\":\"");
        out.push_str(&self.hash.to_hex());
        out.push_str("\",\"signers\":{");
        for (i, s) in self.signers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(&s.to_hex());
            out.push_str("\":{}");
        }
        out.push_str("},\"recents\":{");
        // encoding/json sorts map keys by their encoded text, so uint64 keys sort as strings
        let mut recents: Vec<(String, &Address)> = self.recents.iter().map(|(k, v)| (k.to_string(), v)).collect();
        recents.sort_by(|a, b| a.0.cmp(&b.0));
        for (i, (k, v)) in recents.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(k);
            out.push_str("\":\"");
            out.push_str(&v.to_hex());
            out.push('"');
        }
        out.push_str("},\"votes\":");
        match &self.votes {
            None => out.push_str("null"),
            Some(votes) => {
                out.push('[');
                for (i, v) in votes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"signer\":\"");
                    out.push_str(&v.signer.to_hex());
                    out.push_str("\",\"block\":");
                    out.push_str(&v.block.to_string());
                    out.push_str(",\"address\":\"");
                    out.push_str(&v.address.to_hex());
                    out.push_str("\",\"authorize\":");
                    out.push_str(if v.authorize { "true" } else { "false" });
                    out.push('}');
                }
                out.push(']');
            }
        }
        out.push_str(",\"tally\":{");
        for (i, (a, t)) in self.tally.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(&a.to_hex());
            out.push_str("\":{\"authorize\":");
            out.push_str(if t.authorize { "true" } else { "false" });
            out.push_str(",\"votes\":");
            out.push_str(&t.votes.to_string());
            out.push('}');
        }
        out.push_str("}}");
        out.into_bytes()
    }

    /// Go `json.Unmarshal(blob, snap)` into a fresh snapshot (without `config`/`sigcache`).
    pub fn from_json(blob: &[u8]) -> Result<Snapshot, String> {
        let v: Value = serde_json::from_slice(blob).map_err(|e| e.to_string())?;
        let Value::Object(obj) = &v else {
            return Err("json: cannot unmarshal non-object into Go value of type clique.Snapshot".into());
        };
        let addr = |s: &str| -> Result<Address, String> { Address::unmarshal_text(s.as_bytes()).map_err(|e| e.to_string()) };
        let u64_of = |v: &Value, what: &str| -> Result<u64, String> {
            v.as_u64().ok_or_else(|| format!("json: cannot unmarshal {v} into Go struct field {what} of type uint64"))
        };
        let mut snap = Snapshot {
            config: CliqueConfig::default(),
            sigcache: Arc::new(SigCache::new(1)),
            number: 0,
            hash: Hash::ZERO,
            signers: BTreeSet::new(),
            recents: BTreeMap::new(),
            votes: None,
            tally: BTreeMap::new(),
        };
        if let Some(n) = obj.get("number") {
            snap.number = u64_of(n, "Snapshot.number")?;
        }
        if let Some(h) = obj.get("hash") {
            let s = h.as_str().ok_or("json: cannot unmarshal non-string into Go struct field Snapshot.hash of type common.Hash")?;
            snap.hash = Hash::unmarshal_text(s.as_bytes()).map_err(|e| e.to_string())?;
        }
        if let Some(Value::Object(m)) = obj.get("signers") {
            for k in m.keys() {
                snap.signers.insert(addr(k)?);
            }
        }
        if let Some(Value::Object(m)) = obj.get("recents") {
            for (k, v) in m {
                let n: u64 = k.parse().map_err(|_| format!("json: cannot unmarshal number {k} into Go value of type uint64"))?;
                let s = v.as_str().ok_or("json: cannot unmarshal non-string into Go value of type common.Address")?;
                snap.recents.insert(n, addr(s)?);
            }
        }
        match obj.get("votes") {
            Some(Value::Array(votes)) => {
                let mut out = Vec::with_capacity(votes.len());
                for v in votes {
                    // (a JSON null element is a nil *Vote, which Go would later dereference)
                    let o = v.as_object().ok_or("json: cannot unmarshal non-object into Go value of type clique.Vote")?;
                    let s = |key: &str| -> Result<Address, String> {
                        match o.get(key) {
                            Some(Value::String(s)) => addr(s),
                            None => Ok(Address::ZERO),
                            _ => Err(format!("json: cannot unmarshal non-string into Go struct field Vote.{key} of type common.Address")),
                        }
                    };
                    out.push(Vote {
                        signer: s("signer")?,
                        block: match o.get("block") {
                            Some(b) => u64_of(b, "Vote.block")?,
                            None => 0,
                        },
                        address: s("address")?,
                        authorize: o.get("authorize").and_then(Value::as_bool).unwrap_or(false),
                    });
                }
                snap.votes = Some(out);
            }
            Some(Value::Null) | None => {}
            Some(_) => return Err("json: cannot unmarshal non-array into Go struct field Snapshot.votes of type []*clique.Vote".into()),
        }
        if let Some(Value::Object(m)) = obj.get("tally") {
            for (k, v) in m {
                let o = v.as_object().ok_or("json: cannot unmarshal non-object into Go value of type clique.Tally")?;
                snap.tally.insert(
                    addr(k)?,
                    Tally {
                        authorize: o.get("authorize").and_then(Value::as_bool).unwrap_or(false),
                        votes: o.get("votes").and_then(Value::as_i64).unwrap_or(0),
                    },
                );
            }
        }
        Ok(snap)
    }
}

/// `append([]byte("clique-"), hash[:]...)`
fn db_key(hash: &Hash) -> Vec<u8> {
    let mut key = b"clique-".to_vec();
    key.extend_from_slice(&hash.0);
    key
}

/// The RPC view: Go marshals the exported fields of `Snapshot` with the same layout as
/// [`Snapshot::to_json`].
impl Serialize for Snapshot {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Signers<'a>(&'a BTreeSet<Address>);
        impl Serialize for Signers<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(self.0.len()))?;
                for a in self.0 {
                    m.serialize_entry(&a.to_hex(), &Empty {})?;
                }
                m.end()
            }
        }
        #[derive(Serialize)]
        struct Empty {}
        struct Recents<'a>(&'a BTreeMap<u64, Address>);
        impl Serialize for Recents<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut entries: Vec<(String, String)> = self.0.iter().map(|(k, v)| (k.to_string(), v.to_hex())).collect();
                entries.sort();
                let mut m = s.serialize_map(Some(entries.len()))?;
                for (k, v) in &entries {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
        #[derive(Serialize)]
        struct VoteJson {
            signer: String,
            block: u64,
            address: String,
            authorize: bool,
        }
        struct TallyMap<'a>(&'a BTreeMap<Address, Tally>);
        impl Serialize for TallyMap<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                #[derive(Serialize)]
                struct T {
                    authorize: bool,
                    votes: i64,
                }
                let mut m = s.serialize_map(Some(self.0.len()))?;
                for (a, t) in self.0 {
                    m.serialize_entry(&a.to_hex(), &T { authorize: t.authorize, votes: t.votes })?;
                }
                m.end()
            }
        }
        let votes: Option<Vec<VoteJson>> = self.votes.as_ref().map(|vs| {
            vs.iter()
                .map(|v| VoteJson { signer: v.signer.to_hex(), block: v.block, address: v.address.to_hex(), authorize: v.authorize })
                .collect()
        });
        let mut st = s.serialize_struct("Snapshot", 6)?;
        st.serialize_field("number", &self.number)?;
        st.serialize_field("hash", &self.hash.to_hex())?;
        st.serialize_field("signers", &Signers(&self.signers))?;
        st.serialize_field("recents", &Recents(&self.recents))?;
        st.serialize_field("votes", &votes)?;
        st.serialize_field("tally", &TallyMap(&self.tally))?;
        st.end()
    }
}
