//! Port of `p2p/nodestate/nodestate_test.go`.

use super::*;
use quorum_common::mclock::Simulated;
use quorum_ethdb::memorydb::MemoryDb;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::time::Duration;

const SEC: QDuration = QDuration::SECOND;

#[derive(Clone, Copy)]
enum FType {
    U64,
    Str,
}

fn u64_field_enc(f: &FieldValue) -> Result<Vec<u8>, String> {
    match f.downcast_ref::<u64>() {
        Some(u) => Ok(quorum_rlp::encode(u)),
        None => Err("invalid field type".into()),
    }
}

fn u64_field_dec(enc: &[u8]) -> Result<FieldValue, String> {
    quorum_rlp::decode::<u64>(enc).map(FieldValue::new).map_err(|e| e.to_string())
}

fn string_field_enc(f: &FieldValue) -> Result<Vec<u8>, String> {
    match f.downcast_ref::<String>() {
        Some(s) => Ok(s.as_bytes().to_vec()),
        None => Err("invalid field type".into()),
    }
}

fn string_field_dec(enc: &[u8]) -> Result<FieldValue, String> {
    Ok(FieldValue::new(String::from_utf8_lossy(enc).into_owned()))
}

fn test_setup(flag_persist: &[bool], field_types: &[FType]) -> (Setup, Vec<Flags>, Vec<Field>) {
    let mut setup = Setup::default();
    let flags: Vec<Flags> = flag_persist
        .iter()
        .enumerate()
        .map(|(i, persist)| if *persist { setup.new_persistent_flag(&format!("flag-{i}")) } else { setup.new_flag(&format!("flag-{i}")) })
        .collect();
    let fields: Vec<Field> = field_types
        .iter()
        .enumerate()
        .map(|(i, ft)| match ft {
            FType::U64 => setup.new_persistent_field::<u64>(&format!("field-{i}"), Arc::new(u64_field_enc), Arc::new(u64_field_dec)),
            FType::Str => setup.new_persistent_field::<String>(&format!("field-{i}"), Arc::new(string_field_enc), Arc::new(string_field_dec)),
        })
        .collect();
    (setup, flags, fields)
}

fn test_node(b: u8) -> Node {
    let mut id = ID::default();
    id.0[0] = b;
    let mut r = Record::new();
    r.set_sig(Some((&DummyIdentity(id), &[42]))).unwrap();
    Node::new(&DummyIdentity(id), &r).unwrap()
}

fn mem() -> Arc<dyn KeyValueStore> {
    Arc::new(MemoryDb::new())
}

fn machine(db: &Arc<dyn KeyValueStore>, clock: &Simulated, s: &Setup) -> Arc<NodeStateMachine> {
    NodeStateMachine::new(Some(db.clone()), b"-ns", Arc::new(clock.clone()), s)
}

fn notify(tx: SyncSender<()>) -> StateCallback {
    let tx = Mutex::new(tx);
    Arc::new(move |_n, _o, _n2| {
        tx.lock().unwrap().send(()).unwrap();
    })
}

#[test]
fn callback() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, _) = test_setup(&[false, false, false], &[]);
    let ns = machine(&db, &clock, &s);

    let (tx0, rx0) = sync_channel(1);
    let (tx1, rx1) = sync_channel(1);
    let (tx2, rx2) = sync_channel(1);
    ns.subscribe_state(&flags[0], notify(tx0));
    ns.subscribe_state(&flags[1], notify(tx1));
    ns.subscribe_state(&flags[2], notify(tx2));

    ns.start();

    ns.set_state(&test_node(1), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.set_state(&test_node(1), &flags[1], &Flags::default(), SEC).unwrap();
    ns.set_state(&test_node(1), &flags[2], &Flags::default(), SEC * 2).unwrap();

    // Go selects over the three channels three times; each must deliver once.
    for (i, rx) in [&rx0, &rx1, &rx2].iter().enumerate() {
        rx.recv_timeout(Duration::from_secs(1)).unwrap_or_else(|_| panic!("failed to invoke callback {i}"));
    }
}

#[test]
fn persistent_flags() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, _) = test_setup(&[true, true, true, false], &[]);
    let ns = machine(&db, &clock, &s);

    let (tx, rx) = sync_channel::<()>(5);
    let tx = Mutex::new(tx);
    ns.lock.lock().unwrap().save_node_hook = Some(Arc::new(move |_node: &NodeInfo| {
        tx.lock().unwrap().send(()).unwrap();
    }));

    ns.start();

    ns.set_state(&test_node(1), &flags[0], &Flags::default(), SEC).unwrap(); // state with timeout should not be saved
    ns.set_state(&test_node(2), &flags[1], &Flags::default(), QDuration(0)).unwrap();
    ns.set_state(&test_node(3), &flags[2], &Flags::default(), QDuration(0)).unwrap();
    ns.set_state(&test_node(4), &flags[3], &Flags::default(), QDuration(0)).unwrap();
    ns.set_state(&test_node(5), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.persist(&test_node(5)).unwrap();
    rx.recv_timeout(Duration::from_secs(1)).expect("Timeout");
    ns.stop();

    for _ in 0..2 {
        rx.recv_timeout(Duration::from_secs(1)).expect("Timeout");
    }
    match rx.recv_timeout(Duration::from_millis(100)) {
        Err(RecvTimeoutError::Timeout) => {}
        other => panic!("Unexpected saveNode: {other:?}"),
    }
}

#[test]
fn set_field() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, fields) = test_setup(&[true], &[FType::Str]);
    let ns = machine(&db, &clock, &s);

    let (tx, rx) = sync_channel::<()>(1);
    let tx = Mutex::new(tx);
    ns.lock.lock().unwrap().save_node_hook = Some(Arc::new(move |_node: &NodeInfo| {
        tx.lock().unwrap().send(()).unwrap();
    }));

    ns.start();

    // Set field before setting state
    ns.set_field(&test_node(1), &fields[0], Some(FieldValue::new("hello world".to_string()))).unwrap();
    assert!(ns.get_field(&test_node(1), &fields[0]).is_some(), "Field should be set before setting states");
    ns.set_field(&test_node(1), &fields[0], None).unwrap();
    assert!(ns.get_field(&test_node(1), &fields[0]).is_none(), "Field should be unset");
    // Set field after setting state
    ns.set_state(&test_node(1), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.set_field(&test_node(1), &fields[0], Some(FieldValue::new("hello world".to_string()))).unwrap();
    assert!(ns.get_field(&test_node(1), &fields[0]).is_some(), "Field should be set after setting states");
    assert_eq!(
        ns.set_field(&test_node(1), &fields[0], Some(FieldValue::new(123i32))),
        Err(Error::InvalidField),
        "Invalid field should be rejected"
    );
    // Dirty node should be written back
    ns.stop();
    rx.recv_timeout(Duration::from_secs(1)).expect("Timeout");
}

#[test]
fn set_state() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, _) = test_setup(&[false, false, false], &[]);
    let ns = machine(&db, &clock, &s);

    let (tx, rx) = sync_channel::<(Flags, Flags)>(1);
    let tx = Mutex::new(tx);
    ns.subscribe_state(
        &flags[0].or(&flags[1]),
        Arc::new(move |_n, old, new| {
            tx.lock().unwrap().send((old, new)).unwrap();
        }),
    );

    ns.start();

    let check = |expect_old: Flags, expect_new: Flags, expect_change: bool| {
        if expect_change {
            // Go's select silently falls through after a one second timeout; a missing
            // change is a failure here.
            let (old, new) = rx.recv_timeout(Duration::from_secs(1)).expect("expected state change callback");
            assert!(old.equals(&expect_old), "Old state mismatch");
            assert!(new.equals(&expect_new), "New state mismatch");
            return;
        }
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "Unexpected change");
    };
    let none = Flags::default();
    ns.set_state(&test_node(1), &flags[0], &none, QDuration(0)).unwrap();
    check(none.clone(), flags[0].clone(), true);

    ns.set_state(&test_node(1), &flags[1], &none, QDuration(0)).unwrap();
    check(flags[0].clone(), flags[0].or(&flags[1]), true);

    ns.set_state(&test_node(1), &flags[2], &none, QDuration(0)).unwrap();
    check(none.clone(), none.clone(), false);

    ns.set_state(&test_node(1), &none, &flags[0], QDuration(0)).unwrap();
    check(flags[0].or(&flags[1]), flags[1].clone(), true);

    ns.set_state(&test_node(1), &none, &flags[1], QDuration(0)).unwrap();
    check(flags[1].clone(), none.clone(), true);

    ns.set_state(&test_node(1), &none, &flags[2], QDuration(0)).unwrap();
    check(none.clone(), none.clone(), false);

    ns.set_state(&test_node(1), &flags[0].or(&flags[1]), &none, SEC).unwrap();
    check(none.clone(), flags[0].or(&flags[1]), true);
    clock.run(SEC);
    check(flags[0].or(&flags[1]), none.clone(), true);
}

#[test]
fn persistent_fields() {
    let (db, clock) = (mem(), Simulated::new());
    let (mut s, flags, fields) = test_setup(&[true], &[FType::U64, FType::Str]);
    let ns = machine(&db, &clock, &s);

    ns.start();
    ns.set_state(&test_node(1), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.set_field(&test_node(1), &fields[0], Some(FieldValue::new(100u64))).unwrap();
    ns.set_field(&test_node(1), &fields[1], Some(FieldValue::new("hello world".to_string()))).unwrap();
    ns.stop();

    let ns2 = machine(&db, &clock, &s);
    ns2.start();
    let field0 = ns2.get_field(&test_node(1), &fields[0]).unwrap();
    assert_eq!(field0.downcast_ref::<u64>(), Some(&100), "Field changed");
    let field1 = ns2.get_field(&test_node(1), &fields[1]).unwrap();
    assert_eq!(field1.downcast_ref::<String>().map(|s| s.as_str()), Some("hello world"), "Field changed");

    s.version += 1;
    let ns3 = machine(&db, &clock, &s);
    ns3.start();
    assert!(ns3.get_field(&test_node(1), &fields[0]).is_none(), "Old field version should have been discarded");
}

type Seen = Arc<Mutex<(Flags, Option<FieldValue>, Option<FieldValue>)>>;

#[test]
fn field_sub() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, fields) = test_setup(&[true], &[FType::U64]);
    let ns = machine(&db, &clock, &s);

    let last: Seen = Arc::new(Mutex::new((Flags::default(), None, None)));
    let record = |last: &Seen| -> FieldCallback {
        let last = last.clone();
        Arc::new(move |_n, state, old, new| {
            *last.lock().unwrap() = (state, old.cloned(), new.cloned());
        })
    };
    ns.subscribe_field(&fields[0], record(&last));
    let check = |state: Flags, old: Option<u64>, new: Option<u64>| {
        let l = last.lock().unwrap();
        let (old, new) = (old.map(FieldValue::new), new.map(FieldValue::new));
        assert!(l.0.equals(&state) && l.1 == old && l.2 == new, "Incorrect field sub callback (expected [{state} {old:?} {new:?}], got [{} {:?} {:?}])", l.0, l.1, l.2);
    };
    ns.start();
    ns.set_state(&test_node(1), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.set_field(&test_node(1), &fields[0], Some(FieldValue::new(100u64))).unwrap();
    check(flags[0].clone(), None, Some(100));
    ns.stop();
    check(s.offline_flag(), Some(100), None);

    let ns2 = machine(&db, &clock, &s);
    ns2.subscribe_field(&fields[0], record(&last));
    ns2.start();
    check(s.offline_flag(), None, Some(100));
    ns2.set_state(&test_node(1), &Flags::default(), &flags[0], QDuration(0)).unwrap();
    ns2.set_field(&test_node(1), &fields[0], None).unwrap();
    check(Flags::default(), Some(100), None);
    ns2.stop();
}

#[test]
fn duplicated_flags() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, _) = test_setup(&[true], &[]);
    let ns = machine(&db, &clock, &s);

    let (tx, rx) = sync_channel::<(Flags, Flags)>(1);
    let tx = Mutex::new(tx);
    ns.subscribe_state(
        &flags[0],
        Arc::new(move |_n, old, new| {
            tx.lock().unwrap().send((old, new)).unwrap();
        }),
    );

    ns.start();

    let check = |expect_old: Flags, expect_new: Flags, expect_change: bool| {
        if expect_change {
            let (old, new) = rx.recv_timeout(Duration::from_secs(1)).expect("expected state change callback");
            assert!(old.equals(&expect_old), "Old state mismatch");
            assert!(new.equals(&expect_new), "New state mismatch");
            return;
        }
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "Unexpected change");
    };
    let none = Flags::default();
    ns.set_state(&test_node(1), &flags[0], &none, SEC).unwrap();
    check(none.clone(), flags[0].clone(), true);
    ns.set_state(&test_node(1), &flags[0], &none, SEC * 2).unwrap(); // extend the timeout to 2s
    check(none.clone(), none.clone(), false);

    clock.run(SEC * 2);
    check(flags[0].clone(), none.clone(), true);
    ns.stop();
}

#[test]
fn callback_order() {
    let (db, clock) = (mem(), Simulated::new());
    let (s, flags, _) = test_setup(&[false, false, false, false], &[]);
    let ns = machine(&db, &clock, &s);
    let none = Flags::default();

    let (ns1, f) = (ns.clone(), flags.clone());
    ns.subscribe_state(
        &flags[0],
        Arc::new(move |n, _old, new| {
            if new.equals(&f[0]) {
                ns1.set_state_sub(n, &f[1], &Flags::default(), QDuration(0));
                ns1.set_state_sub(n, &f[2], &Flags::default(), QDuration(0));
            }
        }),
    );
    let (ns2, f) = (ns.clone(), flags.clone());
    ns.subscribe_state(
        &flags[1],
        Arc::new(move |n, _old, new| {
            if new.equals(&f[1]) {
                ns2.set_state_sub(n, &f[3], &Flags::default(), QDuration(0));
            }
        }),
    );
    let last_state = Arc::new(Mutex::new(none));
    let ls = last_state.clone();
    ns.subscribe_state(
        &merge_flags(&[flags[1].clone(), flags[2].clone(), flags[3].clone()]),
        Arc::new(move |_n, old, new| {
            let mut l = ls.lock().unwrap();
            assert!(old.equals(&l), "Wrong callback order");
            *l = new;
        }),
    );

    ns.start();
    ns.set_state(&test_node(1), &flags[0], &Flags::default(), QDuration(0)).unwrap();
    ns.stop();
}
