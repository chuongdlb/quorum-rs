//! Port of `consensus/istanbul/validator.go` (the `Validator`/`ValidatorSet` interfaces and
//! sorters), `config.go` (`ProposerPolicy`) and `validator/{default,validator}.go` (the one
//! implementation of both interfaces, `defaultSet`).
//!
//! Go's `ValidatorSet` interface has a single implementation, so it is the concrete
//! [`DefaultSet`] shared by `Arc` (`pub type ValidatorSet`). The policy registry of Go (every set
//! registers itself so that `ProposerPolicy.Use` can re-sort all of them) holds weak references.

use std::cmp::Ordering;
use std::fmt;
use std::sync::{Arc, Mutex, RwLock, Weak};

use quorum_common::Address;

/// Go `istanbul.Validator`: only `defaultValidator` implements it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Validator {
    address: Address,
}

impl Validator {
    /// Go `validator.New`.
    pub fn new(addr: Address) -> Validator {
        Validator { address: addr }
    }

    pub fn address(&self) -> Address {
        self.address
    }
}

impl fmt::Display for Validator {
    /// Go `defaultValidator.String`: the EIP-55 checksummed address.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.address)
    }
}

/// Go `ValidatorSortByFunc`: the `less` function validators are sorted by.
#[derive(Clone)]
pub enum SortBy {
    /// `ValidatorSortByString`: compares the checksummed hex strings.
    String,
    /// `ValidatorSortByByte`: compares the raw address bytes.
    Byte,
    /// Any other `func(v1, v2 Validator) bool`.
    Custom(Arc<dyn Fn(&Validator, &Validator) -> bool + Send + Sync>),
}

impl SortBy {
    fn less(&self, a: &Validator, b: &Validator) -> bool {
        match self {
            SortBy::String => a.to_string() < b.to_string(),
            SortBy::Byte => a.address().0 < b.address().0,
            SortBy::Custom(f) => f(a, b),
        }
    }

    /// Go `ValidatorSortByFunc.Sort`.
    pub fn sort(&self, validators: &mut [Validator]) {
        validators.sort_by(|a, b| {
            if self.less(a, b) {
                Ordering::Less
            } else if self.less(b, a) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });
    }
}

impl fmt::Debug for SortBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SortBy::String => f.write_str("SortBy::String"),
            SortBy::Byte => f.write_str("SortBy::Byte"),
            SortBy::Custom(_) => f.write_str("SortBy::Custom"),
        }
    }
}

/// Go `ProposerPolicyId`.
pub type ProposerPolicyId = u64;
pub const ROUND_ROBIN: ProposerPolicyId = 0;
pub const STICKY: ProposerPolicyId = 1;

/// Go `ProposerPolicy`: the proposer selection policy and the registry of the validator sets
/// created under it.
pub struct ProposerPolicy {
    pub id: ProposerPolicyId,
    by: RwLock<SortBy>,
    registry: Mutex<Vec<Weak<DefaultSet>>>,
}

impl ProposerPolicy {
    pub fn new_round_robin() -> Arc<ProposerPolicy> {
        Self::new(ROUND_ROBIN)
    }

    pub fn new_sticky() -> Arc<ProposerPolicy> {
        Self::new(STICKY)
    }

    /// Go `NewProposerPolicy`.
    pub fn new(id: ProposerPolicyId) -> Arc<ProposerPolicy> {
        Self::new_by_id_and_sort_func(id, SortBy::String)
    }

    /// Go `NewProposerPolicyByIdAndSortFunc`.
    pub fn new_by_id_and_sort_func(id: ProposerPolicyId, by: SortBy) -> Arc<ProposerPolicy> {
        Arc::new(ProposerPolicy { id, by: RwLock::new(by), registry: Mutex::new(Vec::new()) })
    }

    /// The sort function (Go field `By`).
    pub fn by(&self) -> SortBy {
        self.by.read().unwrap().clone()
    }

    /// Go `Use`: replaces the sort function and re-sorts every registered validator set.
    pub fn use_sort(&self, v: SortBy) {
        *self.by.write().unwrap() = v;
        let sets: Vec<Arc<DefaultSet>> = self.registry.lock().unwrap().iter().filter_map(|w| w.upgrade()).collect();
        for s in sets {
            s.sort_validators();
        }
    }

    /// Go `RegisterValidatorSet`.
    pub fn register_validator_set(&self, set: &Arc<DefaultSet>) {
        self.registry.lock().unwrap().push(Arc::downgrade(set));
    }

    /// Go `ClearRegistry`.
    pub fn clear_registry(&self) {
        self.registry.lock().unwrap().clear();
    }

    /// The number of registered (still alive) sets.
    pub fn registry_len(&self) -> usize {
        self.registry.lock().unwrap().iter().filter(|w| w.upgrade().is_some()).count()
    }
}

impl fmt::Debug for ProposerPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ProposerPolicy{{id: {}, by: {:?}}}", self.id, self.by())
    }
}

struct SetInner {
    validators: Vec<Validator>,
    proposer: Option<Validator>,
}

/// Go `defaultSet`.
pub struct DefaultSet {
    policy: Arc<ProposerPolicy>,
    inner: RwLock<SetInner>,
}

/// Go `istanbul.ValidatorSet`: shared and internally synchronised.
pub type ValidatorSet = Arc<DefaultSet>;

/// Go `validator.NewSet`.
pub fn new_set(addrs: &[Address], policy: &Arc<ProposerPolicy>) -> ValidatorSet {
    DefaultSet::new(addrs, policy)
}

/// Go `validator.ExtractValidators`: the 20-byte chunks of `extra_data` (a trailing partial
/// chunk is dropped).
pub fn extract_validators(extra_data: &[u8]) -> Vec<Address> {
    extra_data.chunks_exact(Address::LEN).map(Address::from_slice).collect()
}

/// Go `validator.ValidExtraData`.
pub fn valid_extra_data(extra_data: &[u8]) -> bool {
    extra_data.len() % Address::LEN == 0
}

/// Go `validator.SortedAddresses`: the addresses of the validators in ascending byte order.
pub fn sorted_addresses(validators: &[Validator]) -> Vec<Address> {
    let mut addrs: Vec<Address> = validators.iter().map(|v| v.address()).collect();
    addrs.sort_by(|a, b| a.0.cmp(&b.0));
    addrs
}

impl DefaultSet {
    /// Go `newDefaultSet`.
    pub fn new(addrs: &[Address], policy: &Arc<ProposerPolicy>) -> ValidatorSet {
        let validators: Vec<Validator> = addrs.iter().map(|a| Validator::new(*a)).collect();
        let set = Arc::new(DefaultSet {
            policy: policy.clone(),
            inner: RwLock::new(SetInner { validators, proposer: None }),
        });
        set.sort_validators();
        // init proposer
        {
            let mut g = set.inner.write().unwrap();
            if !g.validators.is_empty() {
                g.proposer = Some(g.validators[0]);
            }
        }
        policy.register_validator_set(&set);
        set
    }

    pub fn size(&self) -> usize {
        self.inner.read().unwrap().validators.len()
    }

    pub fn list(&self) -> Vec<Validator> {
        self.inner.read().unwrap().validators.clone()
    }

    /// Go `GetByIndex`: `None` for an index out of range.
    pub fn get_by_index(&self, i: u64) -> Option<Validator> {
        let g = self.inner.read().unwrap();
        g.validators.get(usize::try_from(i).unwrap_or(usize::MAX)).copied()
    }

    /// Go `GetByAddress`: `(-1, None)` when the address is not a validator.
    pub fn get_by_address(&self, addr: &Address) -> (isize, Option<Validator>) {
        for (i, val) in self.list().iter().enumerate() {
            if *addr == val.address() {
                return (i as isize, Some(*val));
            }
        }
        (-1, None)
    }

    pub fn get_proposer(&self) -> Option<Validator> {
        self.inner.read().unwrap().proposer
    }

    /// Go `IsProposer` (`reflect.DeepEqual(proposer, validator)`: two nils are equal).
    pub fn is_proposer(&self, address: &Address) -> bool {
        let (_, val) = self.get_by_address(address);
        self.get_proposer() == val
    }

    /// Go `CalcProposer`.
    pub fn calc_proposer(&self, last_proposer: &Address, round: u64) {
        let picked = match self.policy.id {
            STICKY => sticky_proposer(self, last_proposer, round),
            _ => round_robin_proposer(self, last_proposer, round),
        };
        self.inner.write().unwrap().proposer = picked;
    }

    /// Go `SortValidators`.
    pub fn sort_validators(&self) {
        let by = self.policy.by();
        by.sort(&mut self.inner.write().unwrap().validators);
    }

    /// Go `AddValidator`: false if the validator is already part of the set.
    pub fn add_validator(&self, address: &Address) -> bool {
        {
            let mut g = self.inner.write().unwrap();
            if g.validators.iter().any(|v| v.address() == *address) {
                return false;
            }
            g.validators.push(Validator::new(*address));
        }
        self.sort_validators();
        true
    }

    /// Go `RemoveValidator`.
    pub fn remove_validator(&self, address: &Address) -> bool {
        let mut g = self.inner.write().unwrap();
        match g.validators.iter().position(|v| v.address() == *address) {
            Some(i) => {
                g.validators.remove(i);
                true
            }
            None => false,
        }
    }

    /// Go `Copy`: a new set (new registry entry) over the same addresses; the proposer is
    /// recomputed (first validator), not copied.
    pub fn copy(&self) -> ValidatorSet {
        let addrs: Vec<Address> = self.list().iter().map(|v| v.address()).collect();
        DefaultSet::new(&addrs, &self.policy)
    }

    /// Go `F`: `ceil(size / 3) - 1`.
    pub fn f(&self) -> i64 {
        (self.size() as f64 / 3.0).ceil() as i64 - 1
    }

    /// Go `Policy`: the policy id (the sort function is `policy().by()`).
    pub fn policy(&self) -> &Arc<ProposerPolicy> {
        &self.policy
    }
}

impl fmt::Debug for DefaultSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ValidatorSet{:?}", self.list().iter().map(|v| v.address()).collect::<Vec<_>>())
    }
}

fn calc_seed(set: &DefaultSet, proposer: &Address, round: u64) -> u64 {
    let (idx, val) = set.get_by_address(proposer);
    let offset = if val.is_some() { idx } else { 0 };
    (offset as u64).wrapping_add(round)
}

fn empty_address(addr: &Address) -> bool {
    *addr == Address::default()
}

fn round_robin_proposer(set: &DefaultSet, proposer: &Address, round: u64) -> Option<Validator> {
    if set.size() == 0 {
        return None;
    }
    let seed = if empty_address(proposer) { round } else { calc_seed(set, proposer, round).wrapping_add(1) };
    set.get_by_index(seed % set.size() as u64)
}

fn sticky_proposer(set: &DefaultSet, proposer: &Address, round: u64) -> Option<Validator> {
    if set.size() == 0 {
        return None;
    }
    let seed = if empty_address(proposer) { round } else { calc_seed(set, proposer, round) };
    set.get_by_index(seed % set.size() as u64)
}
