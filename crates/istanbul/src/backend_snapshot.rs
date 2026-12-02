//! Port of `consensus/istanbul/backend/snapshot.go`: the voting snapshot, with the exact JSON
//! the Go node stores under `istanbul-snapshot<hash>` (and serves from the RPC API).

use std::collections::BTreeMap;

use quorum_common::{Address, Hash};
use quorum_consensus::Error;
use quorum_ethdb::{KeyValueReader, KeyValueWriter};
use serde_json::Value;

use crate::validator::{new_set, ProposerPolicy, SortBy, ValidatorSet};

/// Go `dbKeySnapshotPrefix`.
pub const DB_KEY_SNAPSHOT_PREFIX: &str = "istanbul-snapshot";

/// Go `Vote`: represents a single vote that an authorized validator made to modify the list
/// of authorizations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    /// Authorized validator that cast this vote
    pub validator: Address,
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
    /// Whether the vote it about authorizing or kicking someone
    pub authorize: bool,
    /// Number of votes until now wanting to pass the proposal
    pub votes: i64,
}

/// Go `Snapshot`: the state of the authorization voting at a given point in time.
pub struct Snapshot {
    /// The number of blocks after which to checkpoint and reset the pending votes
    pub epoch: u64,
    /// Block number where the snapshot was created
    pub number: u64,
    /// Block hash where the snapshot was created
    pub hash: Hash,
    /// List of votes cast in chronological order (`None` is Go's nil slice, which marshals
    /// as `null` rather than `[]`)
    pub votes: Option<Vec<Vote>>,
    /// Current vote tally to avoid recalculating
    pub tally: BTreeMap<Address, Tally>,
    /// Set of authorized validators at this moment
    pub val_set: ValidatorSet,
}

impl Snapshot {
    /// Go `newSnapshot`: creates a new snapshot with the specified startup parameters. This
    /// method does not initialize the set of recent validators, so only ever use if for the
    /// genesis block.
    pub fn new(epoch: u64, number: u64, hash: Hash, val_set: ValidatorSet) -> Snapshot {
        Snapshot { epoch, number, hash, votes: None, tally: BTreeMap::new(), val_set }
    }

    /// Go `loadSnapshot`: an existing snapshot from the database.
    pub fn load(epoch: u64, db: &dyn KeyValueReader, hash: &Hash) -> Result<Snapshot, Error> {
        let mut key = DB_KEY_SNAPSHOT_PREFIX.as_bytes().to_vec();
        key.extend_from_slice(&hash.0);
        let blob = db.get(&key).map_err(Error::other)?;
        let mut snap = Snapshot::from_json(&blob)?;
        snap.epoch = epoch;
        Ok(snap)
    }

    /// Go `store`: inserts the snapshot into the database.
    pub fn store(&self, db: &dyn KeyValueWriter) -> Result<(), Error> {
        let blob = self.to_json();
        let mut key = DB_KEY_SNAPSHOT_PREFIX.as_bytes().to_vec();
        key.extend_from_slice(&self.hash.0);
        db.put(&key, blob.as_bytes()).map_err(Error::other)
    }

    /// Go `copy`: creates a deep copy of the snapshot, though not the individual votes.
    pub fn copy(&self) -> Snapshot {
        Snapshot {
            epoch: self.epoch,
            number: self.number,
            hash: self.hash,
            val_set: self.val_set.copy(),
            votes: Some(self.votes.clone().unwrap_or_default()),
            tally: self.tally.clone(),
        }
    }

    /// Go `checkVote`: returns whether it makes sense to cast the specified vote in the given
    /// snapshot context (e.g. don't try to add an already authorized validator).
    pub fn check_vote(&self, address: &Address, authorize: bool) -> bool {
        let (_, validator) = self.val_set.get_by_address(address);
        (validator.is_some() && !authorize) || (validator.is_none() && authorize)
    }

    /// Go `cast`: adds a new vote into the tally.
    pub fn cast(&mut self, address: &Address, authorize: bool) -> bool {
        // Ensure the vote is meaningful
        if !self.check_vote(address, authorize) {
            return false;
        }
        // Cast the vote into an existing or new tally
        match self.tally.get_mut(address) {
            Some(old) => old.votes += 1,
            None => {
                self.tally.insert(*address, Tally { authorize, votes: 1 });
            }
        }
        true
    }

    /// Go `uncast`: removes a previously cast vote from the tally.
    pub fn uncast(&mut self, address: &Address, authorize: bool) -> bool {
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

    /// Go `validators`: retrieves the list of validators in ascending order.
    pub fn validators(&self) -> Vec<Address> {
        let mut validators: Vec<Address> = self.val_set.list().iter().map(|v| v.address()).collect();
        // (Go's exchange sort, ascending by bytes)
        validators.sort_by(|a, b| a.0.cmp(&b.0));
        validators
    }

    /// Go `MarshalJSON`: field order and spelling are those of `snapshotJSON`; map keys are
    /// sorted by their text form like `encoding/json` does.
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(256);
        s.push_str(&format!("{{\"epoch\":{},\"number\":{},\"hash\":\"{}\",\"votes\":", self.epoch, self.number, self.hash.marshal_text()));
        match &self.votes {
            None => s.push_str("null"),
            Some(votes) => {
                s.push('[');
                for (i, v) in votes.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&format!(
                        "{{\"validator\":\"{}\",\"block\":{},\"address\":\"{}\",\"authorize\":{}}}",
                        v.validator.marshal_text(),
                        v.block,
                        v.address.marshal_text(),
                        v.authorize
                    ));
                }
                s.push(']');
            }
        }
        s.push_str(",\"tally\":{");
        // keys: lower-case hex text, so the byte order of the addresses is the text order
        for (i, (a, t)) in self.tally.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("\"{}\":{{\"authorize\":{},\"votes\":{}}}", a.marshal_text(), t.authorize, t.votes));
        }
        s.push_str("},\"validators\":[");
        for (i, a) in self.validators().iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("\"{}\"", a.marshal_text()));
        }
        s.push_str(&format!("],\"policy\":{}}}", self.val_set.policy().id));
        s
    }

    /// Go `UnmarshalJSON`.
    pub fn from_json(b: &[u8]) -> Result<Snapshot, Error> {
        let v: Value = serde_json::from_slice(b).map_err(Error::other)?;
        let o = v.as_object().ok_or_else(|| Error::msg("json: cannot unmarshal into Go value of type backend.snapshotJSON"))?;
        let epoch = get_u64(o.get("epoch"))?;
        let number = get_u64(o.get("number"))?;
        let hash = match o.get("hash") {
            Some(Value::String(s)) => Hash::unmarshal_text(s.as_bytes()).map_err(Error::other)?,
            None | Some(Value::Null) => Hash::default(),
            _ => return Err(Error::msg("json: cannot unmarshal into Go struct field snapshotJSON.hash of type common.Hash")),
        };
        let votes = match o.get("votes") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => {
                let mut out = Vec::with_capacity(a.len());
                for e in a {
                    let eo = e.as_object().ok_or_else(|| Error::msg("json: bad vote"))?;
                    out.push(Vote {
                        validator: get_addr(eo.get("validator"))?,
                        block: get_u64(eo.get("block"))?,
                        address: get_addr(eo.get("address"))?,
                        authorize: eo.get("authorize").and_then(|x| x.as_bool()).unwrap_or(false),
                    });
                }
                Some(out)
            }
            _ => return Err(Error::msg("json: cannot unmarshal into Go struct field snapshotJSON.votes of type []*backend.Vote")),
        };
        let mut tally = BTreeMap::new();
        if let Some(Value::Object(t)) = o.get("tally") {
            for (k, e) in t {
                let a = Address::unmarshal_text(k.as_bytes()).map_err(Error::other)?;
                let eo = e.as_object().ok_or_else(|| Error::msg("json: bad tally"))?;
                tally.insert(
                    a,
                    Tally {
                        authorize: eo.get("authorize").and_then(|x| x.as_bool()).unwrap_or(false),
                        votes: eo.get("votes").and_then(|x| x.as_i64()).unwrap_or(0),
                    },
                );
            }
        }
        let mut validators = Vec::new();
        if let Some(Value::Array(a)) = o.get("validators") {
            for e in a {
                validators.push(get_addr(Some(e))?);
            }
        }
        let policy_id = get_u64(o.get("policy"))?;
        // ValidatorSortByString for every policy, like Go
        let pp = ProposerPolicy::new_by_id_and_sort_func(policy_id, SortBy::String);
        let val_set = new_set(&validators, &pp);
        Ok(Snapshot { epoch, number, hash, votes, tally, val_set })
    }
}

fn get_u64(v: Option<&Value>) -> Result<u64, Error> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| Error::msg("json: cannot unmarshal number into Go value of type uint64")),
        _ => Err(Error::msg("json: cannot unmarshal into Go value of type uint64")),
    }
}

fn get_addr(v: Option<&Value>) -> Result<Address, Error> {
    match v {
        None | Some(Value::Null) => Ok(Address::default()),
        Some(Value::String(s)) => Address::unmarshal_text(s.as_bytes()).map_err(Error::other),
        _ => Err(Error::msg("json: cannot unmarshal into Go value of type common.Address")),
    }
}

impl serde::Serialize for Snapshot {
    /// What the RPC layer emits for `*Snapshot`: the fields in `snapshotJSON` order.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        struct VoteS<'a>(&'a Vote);
        impl serde::Serialize for VoteS<'_> {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(4))?;
                m.serialize_entry("validator", &self.0.validator.marshal_text())?;
                m.serialize_entry("block", &self.0.block)?;
                m.serialize_entry("address", &self.0.address.marshal_text())?;
                m.serialize_entry("authorize", &self.0.authorize)?;
                m.end()
            }
        }
        struct TallyS<'a>(&'a BTreeMap<Address, Tally>);
        impl serde::Serialize for TallyS<'_> {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                struct T<'a>(&'a Tally);
                impl serde::Serialize for T<'_> {
                    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                        let mut m = s.serialize_map(Some(2))?;
                        m.serialize_entry("authorize", &self.0.authorize)?;
                        m.serialize_entry("votes", &self.0.votes)?;
                        m.end()
                    }
                }
                let mut m = s.serialize_map(Some(self.0.len()))?;
                for (a, t) in self.0 {
                    m.serialize_entry(&a.marshal_text(), &T(t))?;
                }
                m.end()
            }
        }
        let votes: Option<Vec<VoteS>> = self.votes.as_ref().map(|v| v.iter().map(VoteS).collect());
        let validators: Vec<String> = self.validators().iter().map(|a| a.marshal_text()).collect();
        let mut m = s.serialize_map(Some(7))?;
        m.serialize_entry("epoch", &self.epoch)?;
        m.serialize_entry("number", &self.number)?;
        m.serialize_entry("hash", &self.hash.marshal_text())?;
        m.serialize_entry("votes", &votes)?;
        m.serialize_entry("tally", &TallyS(&self.tally))?;
        m.serialize_entry("validators", &validators)?;
        m.serialize_entry("policy", &self.val_set.policy().id)?;
        m.end()
    }
}
