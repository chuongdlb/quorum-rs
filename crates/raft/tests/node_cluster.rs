//! The threaded `Node` driver: three nodes exchanging messages over channels elect a leader,
//! replicate proposals, report role changes and stop cleanly.

use quorum_raft::pb::{ConfChange, ConfChangeType, EntryType, Message};
use quorum_raft::raft::node::{start_node, Context, Peer, Role};
use quorum_raft::raft::{Config, MemoryStorage, Node, Storage};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct Member {
    node: Node,
    applied: Arc<Mutex<Vec<Vec<u8>>>>,
}

fn spawn_member(id: u64, peers: &[Peer], senders: Arc<Mutex<Vec<(u64, Sender<Message>)>>>) -> (Member, Sender<Message>) {
    let st = MemoryStorage::new();
    let mut cfg = Config::new(id, 10, 1, Arc::new(st.clone()) as Arc<dyn Storage>);
    cfg.max_size_per_msg = 4096;
    let node = start_node(&cfg, peers);
    let (tx, rx) = channel::<Message>();
    let applied = Arc::new(Mutex::new(Vec::new()));
    // message pump into the node
    {
        let node = node.clone();
        thread::spawn(move || {
            while let Ok(m) = rx.recv() {
                if node.step(&Context::background(), m).is_err() {
                    break;
                }
            }
        });
    }
    // ticker
    {
        let node = node.clone();
        thread::spawn(move || {
            while !node.is_stopped() {
                thread::sleep(Duration::from_millis(5));
                node.tick();
            }
        });
    }
    // ready loop
    {
        let node = node.clone();
        let applied = applied.clone();
        thread::spawn(move || {
            while let Some(rd) = node.ready() {
                if rd.snapshot.metadata.index != 0 {
                    st.apply_snapshot(rd.snapshot.clone()).unwrap();
                }
                st.append(&rd.entries).unwrap();
                if rd.hard_state.term != 0 || rd.hard_state.vote != 0 || rd.hard_state.commit != 0 {
                    st.set_hard_state(rd.hard_state).unwrap();
                }
                for m in &rd.messages {
                    for (to, s) in senders.lock().unwrap().iter() {
                        if *to == m.to {
                            let _ = s.send(m.clone());
                        }
                    }
                }
                for e in &rd.committed_entries {
                    if e.typ == EntryType::EntryConfChange {
                        let cc = ConfChange::unmarshal(e.data.as_deref().unwrap_or(&[])).unwrap();
                        node.apply_conf_change(&cc);
                    } else if let Some(d) = &e.data {
                        applied.lock().unwrap().push(d.clone());
                    }
                }
                node.advance();
            }
        });
    }
    (Member { node, applied }, tx)
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if f() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {}", what);
}

#[test]
fn three_nodes_elect_replicate_and_report_roles() {
    let peers: Vec<Peer> = (1..=3).map(|id| Peer { id, context: None }).collect();
    let senders = Arc::new(Mutex::new(Vec::new()));
    let mut members = Vec::new();
    for id in 1..=3 {
        let (m, tx) = spawn_member(id, &peers, senders.clone());
        senders.lock().unwrap().push((id, tx));
        members.push(m);
    }
    members[0].node.campaign(&Context::background()).unwrap();
    // exactly one node becomes leader and reports the role through RoleChan
    wait_until("a leader", || members.iter().any(|m| m.node.status().soft_state.lead != 0));
    // the ticker may let another node win the election first; either way exactly one leader
    wait_until("agreement on the leader", || {
        let l = members[0].node.status().soft_state.lead;
        l != 0 && members.iter().all(|m| m.node.status().soft_state.lead == l)
    });
    let lead = members[0].node.status().soft_state.lead;
    let li = (lead - 1) as usize;
    let fi = (li + 1) % 3;
    assert_eq!(members[li].node.role_chan().recv_timeout(Duration::from_secs(10)).unwrap(), Role::Leader);
    assert_eq!(members[fi].node.role_chan().recv_timeout(Duration::from_secs(10)).unwrap(), Role::NotLeader);

    for i in 0..20u8 {
        members[li].node.propose(&Context::with_timeout(Duration::from_secs(10)), vec![b'p', i]).unwrap();
    }
    for m in &members {
        wait_until("all proposals applied", || m.applied.lock().unwrap().len() >= 20);
    }
    let first = members[0].applied.lock().unwrap().clone();
    for m in &members[1..] {
        assert_eq!(*m.applied.lock().unwrap(), first);
    }

    // a proposal on a follower is forwarded to the leader
    members[fi].node.propose(&Context::with_timeout(Duration::from_secs(10)), b"fwd".to_vec()).unwrap();
    wait_until("forwarded proposal", || members.iter().all(|m| m.applied.lock().unwrap().iter().any(|d| d == b"fwd")));

    // proposing with a cancelled context returns the context error rather than blocking
    for m in &members {
        m.node.stop();
    }
    assert_eq!(
        members[0].node.propose(&Context::background(), b"x".to_vec()),
        Err(quorum_raft::raft::RaftError::Stopped)
    );
    // pending role events (the ring keeps only the latest) are drained, then the channel closes
    let rc = members[0].node.role_chan();
    while rc.recv().is_some() {}
    assert_eq!(rc.recv(), None);
}

#[test]
fn proposal_blocks_without_leader_until_context_expires() {
    let peers: Vec<Peer> = (1..=3).map(|id| Peer { id, context: None }).collect();
    let senders = Arc::new(Mutex::new(Vec::new()));
    let (m, tx) = spawn_member(1, &peers, senders.clone());
    senders.lock().unwrap().push((1, tx));
    let t0 = Instant::now();
    let r = m.node.propose(&Context::with_timeout(Duration::from_millis(300)), b"x".to_vec());
    assert_eq!(r, Err(quorum_raft::raft::RaftError::DeadlineExceeded));
    assert!(t0.elapsed() >= Duration::from_millis(250));
    m.node.stop();
}
