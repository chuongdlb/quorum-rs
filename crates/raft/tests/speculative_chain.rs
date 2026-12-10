//! `raft/speculative_chain.go`: scenarios of its three operations (extend, accept, unwind) and
//! the proposed-transaction filter. (The Go package has no test file for it.)

use quorum_common::{Address, Hash, U256};
use quorum_raft::speculative_chain::*;
use quorum_types::{Block, Header, Transaction};
use std::collections::HashMap;
use std::sync::Arc;

fn tx(nonce: u64) -> Arc<Transaction> {
    Arc::new(Transaction::new_transaction(nonce, Address::default(), U256::from(1u64), 21000, U256::ZERO, vec![]))
}

fn block(number: u64, parent: Hash, txs: &[Arc<Transaction>], salt: u8) -> Arc<Block> {
    let h = Header { number: U256::from(number), parent_hash: parent, extra: vec![salt], ..Default::default() };
    Arc::new(Block::new(&h, txs, &[], &[], &mut quorum_trie::StackTrie::new(None)))
}

#[test]
fn extend_accept_in_order_keeps_the_speculative_head() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let t1 = tx(1);
    let b1 = block(1, g.hash(), &[t1.clone()], 1);
    let b2 = block(2, b1.hash(), &[tx(2)], 1);
    c.extend(b1.clone());
    c.extend(b2.clone());
    assert_eq!(c.head.as_ref().unwrap().hash(), b2.hash());
    assert_eq!(c.unapplied_len(), 2);
    assert!(c.proposed_contains(&t1.hash()));
    // the chain accepts b1: the speculative head stays b2, the tx leaves the blacklist
    c.accept(b1.clone());
    assert_eq!(c.head.as_ref().unwrap().hash(), b2.hash());
    assert_eq!(c.unapplied_len(), 1);
    assert!(!c.proposed_contains(&t1.hash()));
    c.accept(b2.clone());
    assert_eq!(c.unapplied_len(), 0);
}

#[test]
fn accepting_a_block_nobody_proposed_moves_the_head() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let other = block(1, g.hash(), &[], 9);
    c.accept(other.clone());
    assert_eq!(c.head.as_ref().unwrap().hash(), other.hash());
}

#[test]
fn accepting_a_different_block_clears_the_speculative_state() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let t1 = tx(1);
    let mine = block(1, g.hash(), &[t1.clone()], 1);
    c.extend(mine.clone());
    let theirs = block(1, g.hash(), &[], 2);
    c.accept(theirs.clone());
    assert_eq!(c.head.as_ref().unwrap().hash(), theirs.hash());
    assert_eq!(c.unapplied_len(), 0);
    assert!(!c.proposed_contains(&t1.hash()));
}

#[test]
fn unwind_pops_from_the_end_and_guards_descendants() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let (ta, tb, tc) = (tx(1), tx(2), tx(3));
    let a = block(1, g.hash(), &[ta.clone()], 1);
    let b = block(2, a.hash(), &[tb.clone()], 1);
    let d = block(3, b.hash(), &[tc.clone()], 1);
    c.extend(a.clone());
    c.extend(b.clone());
    c.extend(d.clone());
    // block `b` was ruled invalid by raft: d is popped first (a descendant, guarded), then b
    let head = block(0, Hash::default(), &[], 7);
    c.unwind_from(b.hash(), head.clone());
    assert_eq!(c.unapplied_len(), 1);
    assert_eq!(c.head.as_ref().unwrap().hash(), a.hash(), "head is the last remaining speculative block");
    assert!(c.guard_contains(&d.hash()));
    assert!(!c.guard_contains(&b.hash()));
    assert!(!c.proposed_contains(&tb.hash()) && !c.proposed_contains(&tc.hash()));
    assert!(c.proposed_contains(&ta.hash()));
    // raft later rules d invalid too: it is only removed from the guard
    c.unwind_from(d.hash(), head.clone());
    assert!(!c.guard_contains(&d.hash()));
    assert_eq!(c.unapplied_len(), 1);
    // unwinding the first block empties the queue and returns to the chain head
    c.unwind_from(a.hash(), head.clone());
    assert_eq!(c.unapplied_len(), 0);
    assert_eq!(c.head.as_ref().unwrap().hash(), head.hash());
}

#[test]
fn unwind_of_an_unknown_block_pops_everything() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let a = block(1, g.hash(), &[], 1);
    let b = block(2, a.hash(), &[], 1);
    c.extend(a.clone());
    c.extend(b.clone());
    let head = block(0, Hash::default(), &[], 7);
    c.unwind_from(Hash::default(), head.clone());
    assert_eq!(c.unapplied_len(), 0);
    assert_eq!(c.head.as_ref().unwrap().hash(), head.hash());
    // both were put in the guard
    assert!(c.guard_contains(&a.hash()) && c.guard_contains(&b.hash()));
}

#[test]
fn without_proposed_txes_filters_and_drops_empty_accounts() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let (t1, t2, t3) = (tx(1), tx(2), tx(3));
    c.extend(block(1, g.hash(), &[t1.clone(), t2.clone()], 1));
    let (a1, a2) = (Address::from([1u8; 20]), Address::from([2u8; 20]));
    let mut all: AddressTxes = HashMap::new();
    all.insert(a1, vec![t1.clone(), t2.clone()]);
    all.insert(a2, vec![t3.clone(), t1.clone()]);
    let out = c.without_proposed_txes(all);
    assert!(!out.contains_key(&a1), "an account whose txes are all proposed disappears");
    assert_eq!(out[&a2].iter().map(|t| t.hash()).collect::<Vec<_>>(), vec![t3.hash()]);
}

#[test]
fn clear_resets_everything() {
    let g = block(0, Hash::default(), &[], 0);
    let mut c = SpeculativeChain::new();
    c.clear(g.clone());
    let t = tx(1);
    c.extend(block(1, g.hash(), &[t.clone()], 1));
    let h = block(5, Hash::default(), &[], 3);
    c.clear(h.clone());
    assert_eq!((c.unapplied_len(), c.proposed_contains(&t.hash())), (0, false));
    assert_eq!(c.head.as_ref().unwrap().hash(), h.hash());
}
