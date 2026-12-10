//! The engine's clock decisions under a fixed clock.
//!
//! `engine_util::set_clock` is process wide, so the checks run in a child process of the test
//! binary (the test re-executes itself with `ISTANBUL_FIXED_CLOCK_CHILD` set); the parent test
//! fails unless the child reports that it ran all of its checks. The real-clock differential
//! against Go is `net_diff::net_time_decisions_match_go`; this one pins the exact boundaries
//! that Go's `time.Now()` based rules draw:
//!
//! * `VerifyHeader` rejects a header whose time is greater than `now + AllowedFutureBlockTime`
//!   (whole seconds, `time.Now().Unix()`) with `ErrFutureBlock`, and accepts one at the limit;
//! * `Verify` of such a proposal returns `time.Unix(header.Time, 0).Sub(time.Now())`, with the
//!   sub-second part of the clock included.

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use quorum_consensus::{Engine, Istanbul, ERR_FUTURE_BLOCK};
use quorum_types::{Block, Header};

use super::backend_harness::*;
use crate::backend::Backend;
use crate::engine_util::set_clock;

const CHILD: &str = "ISTANBUL_FIXED_CLOCK_CHILD";
const CHECKS: usize = 11;

#[test]
fn fixed_clock_decisions() {
    if std::env::var(CHILD).is_err() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::engine_clock::fixed_clock_decisions", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "the fixed-clock child failed:\n{text}");
        assert!(text.contains(&format!("fixed-clock checks: {CHECKS}")), "the child did not run its checks:\n{text}");
        return;
    }

    let now_s: u64 = 2_000_000_000;
    set_clock(Some(Duration::from_millis(now_s * 1000 + 250)));
    let mut checks = 0;

    // QBFT with 3 seconds of allowed future block time
    let (chain, engine) = new_block_chain_with(1, Some(0), |c| c.allowed_future_block_time = 3);
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let with_time = |t: u64| -> Header {
        let mut h = block.header();
        h.time = t;
        h
    };
    for (t, future) in [(now_s - 1, false), (now_s, false), (now_s + 3, false), (now_s + 4, true), (now_s + 1000, true)] {
        let res = engine.verify_header(&*chain, &with_time(t), false);
        assert_eq!(res == Err(ERR_FUTURE_BLOCK), future, "VerifyHeader of a header {} s after now: {res:?}", t as i64 - now_s as i64);
        checks += 1;
    }
    engine.stop().unwrap();

    // no allowed future time: Verify reports how long to wait, with the sub-second clock
    let (chain, engine) = new_block_chain_with(1, Some(0), |_| {});
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    for (secs_ahead, want) in [(1u64, Duration::from_millis(750)), (2, Duration::from_millis(1750)), (60, Duration::from_millis(59_750))] {
        let mut h = block.header();
        h.time = now_s + secs_ahead;
        let proposal = Arc::new(Block::new_with_header(&h));
        let (d, res) = Backend::verify(&*engine, &(proposal as crate::types::Proposal));
        assert_eq!(res.err(), Some(ERR_FUTURE_BLOCK), "proposal {secs_ahead} s ahead");
        assert_eq!(d, want, "wait before a proposal {secs_ahead} s ahead");
        checks += 1;
    }
    // a proposal that is not in the future gets no wait
    let mut h = block.header();
    h.time = now_s;
    let (d, res) = Backend::verify(&*engine, &(Arc::new(Block::new_with_header(&h)) as crate::types::Proposal));
    assert_ne!(res.err(), Some(ERR_FUTURE_BLOCK));
    assert_eq!(d, Duration::ZERO);
    checks += 1;
    engine.stop().unwrap();

    // an IBFT chain draws the same line
    let (chain, engine) = new_block_chain_with(1, None, |c| c.allowed_future_block_time = 1);
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    for (t, future) in [(now_s + 1, false), (now_s + 2, true)] {
        let mut h = block.header();
        h.time = t;
        let res = engine.verify_header(&*chain, &h, false);
        assert_eq!(res == Err(ERR_FUTURE_BLOCK), future, "IBFT VerifyHeader at now+{}: {res:?}", t - now_s);
        checks += 1;
    }
    engine.stop().unwrap();

    set_clock(None);
    println!("fixed-clock checks: {checks}");
}
