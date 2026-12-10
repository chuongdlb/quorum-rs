//! A header-only test chain standing in for Go's `core.BlockChain` + `core.GenerateChain`:
//! the clique engine only ever asks the chain for headers and the chain config.

use crate::*;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, Engine, Error};
use quorum_crypto::PrivateKey;
use quorum_params::{ChainConfig, CliqueConfig, TEST_CHAIN_CONFIG};
use quorum_types::{Header, EMPTY_UNCLE_HASH};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub struct TestChain {
    config: ChainConfig,
    inner: RwLock<Inner>,
}

#[derive(Default)]
struct Inner {
    by_hash: HashMap<Hash, Arc<Header>>,
    canonical: HashMap<u64, Arc<Header>>,
    head: Option<Arc<Header>>,
}

impl TestChain {
    pub fn new(clique: CliqueConfig, genesis: Header) -> Arc<TestChain> {
        let mut config = TEST_CHAIN_CONFIG.clone();
        config.clique = Some(clique);
        let chain = Arc::new(TestChain { config, inner: RwLock::new(Inner::default()) });
        chain.insert(Arc::new(genesis));
        chain
    }

    /// Writes a header (the part of Go's `InsertChain` the engine can observe).
    pub fn insert(&self, header: Arc<Header>) {
        let mut g = self.inner.write().unwrap();
        g.by_hash.insert(header.hash(), header.clone());
        g.canonical.insert(header_number(&header), header.clone());
        g.head = Some(header);
    }

    /// Go `InsertChain`, header level: verify the whole batch with the engine's
    /// `VerifyHeaders` against the chain, stopping at the first failure; each verified header
    /// is written before the next result is awaited. Returns the index of the failing header
    /// with its error.
    pub fn insert_chain(self: &Arc<Self>, engine: &Clique, batch: &[Arc<Header>]) -> Result<(), (usize, Error)> {
        let seals = vec![true; batch.len()];
        let (abort, results) = engine.verify_headers(self.clone(), batch.to_vec(), seals);
        for (i, header) in batch.iter().enumerate() {
            match results.recv().expect("verification result") {
                Ok(()) => self.insert(header.clone()),
                Err(e) => {
                    abort.close();
                    return Err((i, e));
                }
            }
        }
        abort.close();
        Ok(())
    }
}

impl ChainHeaderReader for TestChain {
    fn config(&self) -> &ChainConfig {
        &self.config
    }
    fn current_header(&self) -> Arc<Header> {
        self.inner.read().unwrap().head.clone().expect("head")
    }
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        self.inner.read().unwrap().by_hash.get(hash).filter(|h| header_number(h) == number).cloned()
    }
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        self.inner.read().unwrap().canonical.get(&number).cloned()
    }
    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        self.inner.read().unwrap().by_hash.get(hash).cloned()
    }
}

/// Go `testerAccountPool`: maps the textual names used in the tests to actual keys.
#[derive(Default)]
pub struct AccountPool {
    accounts: HashMap<String, PrivateKey>,
}

impl AccountPool {
    /// Go `address`: the address of a tester account by label, creating a new account if no
    /// previous one exists yet (the empty label is the zero address).
    pub fn address(&mut self, account: &str) -> Address {
        if account.is_empty() {
            return Address::ZERO;
        }
        let key = self.accounts.entry(account.to_string()).or_insert_with(quorum_crypto::generate_key);
        quorum_crypto::pubkey_to_address(&key.public_key())
    }

    /// Go `checkpoint`: embeds the sorted signer list into the header's extra-data.
    pub fn checkpoint(&mut self, header: &mut Header, signers: &[&str]) {
        let mut auths: Vec<Address> = signers.iter().map(|s| self.address(s)).collect();
        auths.sort();
        for (i, auth) in auths.iter().enumerate() {
            let off = EXTRA_VANITY + i * Address::LEN;
            header.extra[off..off + Address::LEN].copy_from_slice(&auth.0);
        }
    }

    /// Go `sign`: calculates a Clique digital signature for the given header and embeds it
    /// into the header's extra-data.
    pub fn sign(&mut self, header: &mut Header, signer: &str) {
        let key = self.accounts.entry(signer.to_string()).or_insert_with(quorum_crypto::generate_key);
        let sig = quorum_crypto::sign(&seal_hash(header).0, key).expect("sign");
        let n = header.extra.len();
        header.extra[n - EXTRA_SEAL..].copy_from_slice(&sig);
    }

    pub fn key(&self, account: &str) -> &PrivateKey {
        &self.accounts[account]
    }
}

/// A genesis header whose extra-data lists `signers` (sorted).
pub fn genesis_header(signers: &[Address]) -> Header {
    let mut extra = vec![0u8; EXTRA_VANITY + Address::LEN * signers.len() + EXTRA_SEAL];
    for (i, s) in signers.iter().enumerate() {
        extra[EXTRA_VANITY + i * Address::LEN..EXTRA_VANITY + (i + 1) * Address::LEN].copy_from_slice(&s.0);
    }
    Header {
        difficulty: U256::from(131072u64),
        gas_limit: 4_712_388,
        extra,
        uncle_hash: EMPTY_UNCLE_HASH,
        ..Default::default()
    }
}
