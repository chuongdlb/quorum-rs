//! Port of `consensus/clique/snapshot_test.go`: `TestClique`. The scenario table below was
//! generated from the Go source (24 scenarios, 118 votes); the runner mirrors the Go test with
//! a header-only chain (see `chain.rs`) in place of `core.NewBlockChain`/`GenerateChain`.

use super::chain::*;
use crate::*;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_params::CliqueConfig;
use quorum_types::{BlockNonce, Header, EMPTY_UNCLE_HASH};
use std::sync::Arc;

/// Go `testerVote`: a single block signed by a particular account, where the account may or
/// may not have cast a Clique vote.
struct V {
    signer: &'static str,
    voted: &'static str,
    auth: bool,
    checkpoint: Option<&'static [&'static str]>,
    newbatch: bool,
}

struct Scenario {
    epoch: u64,
    signers: &'static [&'static str],
    votes: Vec<V>,
    results: &'static [&'static str],
    failure: Option<Error>,
}

fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            // Single signer, no votes cast
            epoch: 0,
            signers: &["A"],
            votes: vec![
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A"],
            failure: None,
        },
        Scenario {
            // Single signer, voting to add two others (only accept first, second needs 2 votes)
            epoch: 0,
            signers: &["A"],
            votes: vec![
                V { signer: "A", voted: "B", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Two signers, voting to add three others (only accept first two, third needs 3 votes already)
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: true, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "E", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "E", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C", "D"],
            failure: None,
        },
        Scenario {
            // Single signer, dropping itself (weird, but one less cornercase by explicitly allowing this)
            epoch: 0,
            signers: &["A"],
            votes: vec![
                V { signer: "A", voted: "A", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &[],
            failure: None,
        },
        Scenario {
            // Two signers, actually needing mutual consent to drop either of them (not fulfilled)
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Two signers, actually needing mutual consent to drop either of them (fulfilled)
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "B", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A"],
            failure: None,
        },
        Scenario {
            // Three signers, two of them deciding to drop the third
            epoch: 0,
            signers: &["A", "B", "C"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Four signers, consensus of two not being enough to drop anyone
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C", "D"],
            failure: None,
        },
        Scenario {
            // Four signers, consensus of three already being enough to drop someone
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "D", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C"],
            failure: None,
        },
        Scenario {
            // Authorizations are counted once per signer per target
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Authorizing multiple accounts concurrently is permitted
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: true, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C", "D"],
            failure: None,
        },
        Scenario {
            // Deauthorizations are counted once per signer per target
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Deauthorizing multiple accounts concurrently is permitted
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Votes from deauthorized signers are discarded immediately (deauth votes)
            epoch: 0,
            signers: &["A", "B", "C"],
            votes: vec![
                V { signer: "C", voted: "B", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "B", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Votes from deauthorized signers are discarded immediately (auth votes)
            epoch: 0,
            signers: &["A", "B", "C"],
            votes: vec![
                V { signer: "C", voted: "D", auth: true, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Cascading changes are not allowed, only the account being voted on may change
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "D", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C"],
            failure: None,
        },
        Scenario {
            // Changes reaching consensus out of bounds (via a deauth) execute on touch
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // Changes reaching consensus out of bounds (via a deauth) may go out of consensus on first touch
            epoch: 0,
            signers: &["A", "B", "C", "D"],
            votes: vec![
                V { signer: "A", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "D", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B", "C"],
            failure: None,
        },
        Scenario {
            // Ensure that pending votes don't survive authorization status changes. This corner case can only appear if a signer is quickly added, removed and then 
            epoch: 0,
            signers: &["A", "B", "C", "D", "E"],
            votes: vec![
                V { signer: "A", voted: "F", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "F", auth: true, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "F", auth: true, checkpoint: None, newbatch: false },
                V { signer: "D", voted: "F", auth: false, checkpoint: None, newbatch: false },
                V { signer: "E", voted: "F", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "F", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "F", auth: false, checkpoint: None, newbatch: false },
                V { signer: "D", voted: "F", auth: true, checkpoint: None, newbatch: false },
                V { signer: "E", voted: "F", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "A", auth: false, checkpoint: None, newbatch: false },
                V { signer: "C", voted: "A", auth: false, checkpoint: None, newbatch: false },
                V { signer: "D", voted: "A", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "F", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["B", "C", "D", "E", "F"],
            failure: None,
        },
        Scenario {
            // Epoch transitions reset all votes to allow chain checkpointing
            epoch: 3,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "C", auth: true, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: Some(&["A", "B"]), newbatch: false },
                V { signer: "B", voted: "C", auth: true, checkpoint: None, newbatch: false },
            ],
            results: &["A", "B"],
            failure: None,
        },
        Scenario {
            // An unauthorized signer should not be able to sign blocks
            epoch: 0,
            signers: &["A"],
            votes: vec![
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &[],
            failure: Some(err_unauthorized_signer()),
        },
        Scenario {
            // An authorized signer that signed recenty should not be able to sign again
            epoch: 0,
            signers: &["A", "B"],
            votes: vec![
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &[],
            failure: Some(err_recently_signed()),
        },
        Scenario {
            // Recent signatures should not reset on checkpoint blocks imported in a batch
            epoch: 3,
            signers: &["A", "B", "C"],
            votes: vec![
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: Some(&["A", "B", "C"]), newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
            ],
            results: &[],
            failure: Some(err_recently_signed()),
        },
        Scenario {
            // Recent signatures should not reset on checkpoint blocks imported in a new batch (https://github.com/ethereum/go-ethereum/issues/17593). Whilst this se
            epoch: 3,
            signers: &["A", "B", "C"],
            votes: vec![
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "B", voted: "", auth: false, checkpoint: None, newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: Some(&["A", "B", "C"]), newbatch: false },
                V { signer: "A", voted: "", auth: false, checkpoint: None, newbatch: true },
            ],
            results: &[],
            failure: Some(err_recently_signed()),
        },
    ]
}

/// Tests that Clique signer voting is evaluated correctly for various simple and complex
/// scenarios, as well as that a few special corner cases fail correctly.
#[test]
fn test_clique() {
    for (i, tt) in scenarios().into_iter().enumerate() {
        // Create the account pool and generate the initial set of signers
        let mut accounts = AccountPool::default();
        let mut signers: Vec<Address> = tt.signers.iter().map(|s| accounts.address(s)).collect();
        signers.sort();

        // Create the genesis block with the initial set of signers and a pristine chain
        let genesis = genesis_header(&signers);
        let clique_cfg = CliqueConfig { period: 1, epoch: tt.epoch, allowed_future_block_time: 0 };
        let chain = TestChain::new(clique_cfg, genesis.clone());
        let mut engine = Clique::with_options(&clique_cfg, Arc::new(MemoryDb::new()), true);

        // Assemble a chain of headers from the cast votes (core.GenerateChain: 10s apart)
        let mut headers: Vec<Arc<Header>> = Vec::new();
        let mut parent = genesis.hash();
        for (j, vote) in tt.votes.iter().enumerate() {
            let mut header = Header {
                parent_hash: parent,
                number: U256::from(j as u64 + 1),
                time: 10 * (j as u64 + 1),
                gas_limit: 4_712_388,
                uncle_hash: EMPTY_UNCLE_HASH,
                coinbase: accounts.address(vote.voted),
                ..Default::default()
            };
            if vote.auth {
                header.nonce = BlockNonce(NONCE_AUTH_VOTE);
            }
            header.extra = vec![0u8; EXTRA_VANITY + EXTRA_SEAL];
            if let Some(auths) = vote.checkpoint {
                header.extra = vec![0u8; EXTRA_VANITY + auths.len() * Address::LEN + EXTRA_SEAL];
                accounts.checkpoint(&mut header, auths);
            }
            header.difficulty = U256::from(DIFF_IN_TURN); // Ignored, we just need a valid number

            // Generate the signature, embed it into the header and the block
            accounts.sign(&mut header, vote.signer);
            parent = header.hash();
            headers.push(Arc::new(header));
        }
        // Split the blocks up into individual import batches (cornercase testing)
        let mut batches: Vec<Vec<Arc<Header>>> = vec![Vec::new()];
        for (j, header) in headers.iter().enumerate() {
            if tt.votes[j].newbatch {
                batches.push(Vec::new());
            }
            batches.last_mut().unwrap().push(header.clone());
        }
        // Pass all the headers through clique and ensure tallying succeeds
        for (j, batch) in batches[..batches.len() - 1].iter().enumerate() {
            if let Err((k, err)) = chain.insert_chain(&engine, batch) {
                panic!("test {i}: failed to import batch {j}, block {k}: {err}");
            }
        }
        let got = chain.insert_chain(&engine, batches.last().unwrap()).err().map(|(_, e)| e);
        assert_eq!(got, tt.failure, "test {i}: failure mismatch: have {got:?}, want {:?}", tt.failure);
        if tt.failure.is_some() {
            continue;
        }
        // No failure was produced or requested, generate the final voting snapshot
        let head = headers.last().unwrap();
        let snap = engine
            .snapshot(&*chain, header_number(head), head.hash(), &[])
            .unwrap_or_else(|e| panic!("test {i}: failed to retrieve voting snapshot: {e}"));

        // Verify the final list of signers against the expected ones
        let mut want: Vec<Address> = tt.results.iter().map(|s| accounts.address(s)).collect();
        want.sort();
        assert_eq!(snap.signers(), want, "test {i}: signers mismatch");

        // The snapshot always has the Go JSON form and round-trips through it
        let json = snap.to_json();
        let back = Snapshot::from_json(&json).unwrap();
        assert_eq!(back.to_json(), json, "test {i}: JSON round trip");
        let _ = &mut engine;
        let _ = Hash::ZERO;
    }
}
