//! Differential tests against the Go `trie` package (GoQuorum 24.4.1): random operation scripts
//! are executed by the Go oracle (`tests/oracle/main.go`) and by this crate; every output line
//! (roots, committed database digests, iteration digests, proofs, range proof verdicts and error
//! texts, stack trie output, sync request order, database size accounting) must be identical.
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::gorand::Rand;
use common::run_oracle;
use quorum_common::{keccak256, Hash};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Batcher, KeyValueReader, KeyValueWriter, Iteratee};
use quorum_trie::*;
use tiny_keccak::{Hasher as _, Keccak};

// ---------------------------------------------------------------------------------------------
// digest helpers (same encoding as the Go oracle)

struct Digest(Keccak);

impl Digest {
    fn new() -> Digest {
        Digest(Keccak::v256())
    }
    fn add(&mut self, parts: &[&[u8]]) {
        for p in parts {
            self.0.update(&(p.len() as u32).to_be_bytes());
            self.0.update(p);
        }
    }
    fn sum(self) -> String {
        let mut o = [0u8; 32];
        self.0.finalize(&mut o);
        hex::encode(o)
    }
}

fn hx(b: &[u8]) -> String {
    if b.is_empty() {
        "-".into()
    } else {
        hex::encode(b)
    }
}

fn unhx(s: &str) -> Vec<u8> {
    if s == "-" {
        vec![]
    } else {
        hex::decode(s).unwrap()
    }
}

fn hex0x(h: &Hash) -> String {
    format!("0x{}", hex::encode(h.0))
}

fn disk_digest(db: &dyn Iteratee) -> String {
    let mut d = Digest::new();
    let mut it = db.new_iterator(&[], &[]);
    let mut n = 0;
    while it.next() {
        d.add(&[it.key(), it.value()]);
        n += 1;
    }
    it.release();
    format!("{}:{}", n, d.sum())
}

struct Sponge(Mutex<Digest>);

impl KeyValueWriter for Sponge {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.lock().unwrap().add(&[key, value]);
        Ok(())
    }
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("delete")
    }
}

// ---------------------------------------------------------------------------------------------
// the Rust script executor

enum Tr {
    Plain(Trie),
    Secure(SecureTrie),
}

struct Env {
    secure: bool,
    disk: Arc<MemoryDb>,
    db: Arc<Database>,
    tr: Tr,
    last: Hash,
    snaps: Vec<Hash>,
    t2: Option<Trie>,
    last2: Hash,
}

fn err_str<E: std::fmt::Display>(r: Result<(), E>) -> String {
    match r {
        Ok(()) => "ok".into(),
        Err(e) => format!("err={}", e),
    }
}

impl Env {
    fn open(&mut self, root: Hash) {
        self.tr = if self.secure {
            Tr::Secure(SecureTrie::new(root, self.db.clone()).unwrap())
        } else {
            Tr::Plain(Trie::new(root, self.db.clone()).unwrap())
        };
    }

    fn hash(&mut self) -> Hash {
        match &mut self.tr {
            Tr::Plain(t) => t.hash(),
            Tr::Secure(t) => t.hash(),
        }
    }

    fn commit(&mut self, cb: Option<&mut LeafCallback<'_>>) -> Hash {
        match &mut self.tr {
            Tr::Plain(t) => t.commit(cb),
            Tr::Secure(t) => t.commit(cb),
        }
    }

    fn node_iterator(&mut self, start: &[u8]) -> Box<dyn NodeIterator> {
        match &mut self.tr {
            Tr::Plain(t) => t.node_iterator(start),
            Tr::Secure(t) => t.node_iterator(start),
        }
    }

    fn prove(&mut self, key: &[u8], proof: &MemoryDb) -> Result<(), MissingNodeError> {
        match &mut self.tr {
            Tr::Plain(t) => t.prove(key, 0, proof),
            Tr::Secure(t) => t.prove(key, 0, proof),
        }
    }

    fn try_get_node(&mut self, path: &[u8]) -> Result<(Option<Vec<u8>>, usize), (usize, GetNodeError)> {
        match &mut self.tr {
            Tr::Plain(t) => t.try_get_node(path),
            Tr::Secure(t) => t.try_get_node(path),
        }
    }

    fn leaves(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = vec![];
        let mut it = Iterator::new(self.node_iterator(&[]));
        while it.next() {
            out.push((it.key.clone(), it.value.clone()));
        }
        out
    }

    fn sizes(&self) -> String {
        let (a, b) = self.db.size();
        format!("nodes={} size={:.0}/{:.0}", self.db.nodes().len(), a, b)
    }
}

fn increse(key: &[u8]) -> Vec<u8> {
    let mut key = key.to_vec();
    for i in (0..key.len()).rev() {
        key[i] = key[i].wrapping_add(1);
        if key[i] != 0 {
            break;
        }
    }
    key
}

fn decrese(key: &[u8]) -> Vec<u8> {
    let mut key = key.to_vec();
    for i in (0..key.len()).rev() {
        key[i] = key[i].wrapping_sub(1);
        if key[i] != 0xff {
            break;
        }
    }
    key
}

fn run_rust(script: &[String]) -> Vec<String> {
    let mut env: Option<Env> = None;
    let mut out = Vec::new();
    for line in script {
        let f: Vec<&str> = line.split_whitespace().collect();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(&mut env, &f)));
        match r {
            Ok(s) => out.push(s),
            Err(_) => {
                // Go recovers from panics and prints "panic"; the state is unspecified after
                // that, so the comparison stops at the first panic.
                out.push("panic".into());
                break;
            }
        }
    }
    out
}

fn step(pe: &mut Option<Env>, f: &[&str]) -> String {
    let op = f[0];
    if op == "new" {
        let cache: usize = f[2].parse().unwrap();
        let disk = Arc::new(MemoryDb::new());
        let cfg = Config { cache, journal: String::new(), preimages: f[3] == "1" };
        let db = Database::with_config(disk.clone(), Some(&cfg));
        let mut e = Env { secure: f[1] == "secure", disk, db, tr: Tr::Plain(Trie::default()), last: Hash::ZERO, snaps: vec![], t2: None, last2: Hash::ZERO };
        e.open(Hash::ZERO);
        *pe = Some(e);
        return "ok".into();
    }
    let e = pe.as_mut().unwrap();
    match op {
        "update" => {
            let (k, v) = (unhx(f[1]), unhx(f[2]));
            match &mut e.tr {
                Tr::Plain(t) => err_str(t.try_update(&k, &v)),
                Tr::Secure(t) => err_str(t.try_update(&k, &v)),
            }
        }
        "delete" => {
            let k = unhx(f[1]);
            match &mut e.tr {
                Tr::Plain(t) => err_str(t.try_delete(&k)),
                Tr::Secure(t) => err_str(t.try_delete(&k)),
            }
        }
        "get" => {
            let k = unhx(f[1]);
            let r = match &mut e.tr {
                Tr::Plain(t) => t.try_get(&k),
                Tr::Secure(t) => t.try_get(&k),
            };
            match r {
                Err(err) => format!("err={}", err),
                Ok(None) => "nil".into(),
                Ok(Some(v)) => hx(&v),
            }
        }
        "hash" => hex0x(&e.hash()),
        "commit" => {
            let h = e.commit(None);
            e.last = h;
            hex0x(&h)
        }
        "commitcb" => {
            let mut d = Digest::new();
            let mut n = 0;
            let mut cb = |paths: &[Vec<u8>], hexpath: &[u8], l: &[u8], parent: Hash| -> Result<(), LeafError> {
                d.add(&[l, &parent.0]);
                for p in paths {
                    d.add(&[p]);
                }
                d.add(&[hexpath]);
                n += 1;
                Ok(())
            };
            let h = e.commit(Some(&mut cb));
            e.last = h;
            format!("{} {} {}", hex0x(&h), n, d.sum())
        }
        "reset" => {
            let h = e.commit(None);
            e.last = h;
            e.open(h);
            hex0x(&h)
        }
        "dbcommit" => match e.db.commit(e.last, false, None) {
            Err(err) => format!("err={}", err),
            Ok(()) => format!("{} {}", disk_digest(&*e.disk), e.sizes()),
        },
        "dbcommitcb" => {
            let mut d = Digest::new();
            let r = e.db.commit(e.last, false, Some(&mut |h: Hash| d.add(&[&h.0])));
            match r {
                Err(err) => format!("err={}", err),
                Ok(()) => format!("{} cb={} {}", disk_digest(&*e.disk), d.sum(), e.sizes()),
            }
        }
        "cap" => {
            let lim: f64 = f[1].parse().unwrap();
            match e.db.cap(lim) {
                Err(err) => format!("err={}", err),
                Ok(()) => format!("{} {}", disk_digest(&*e.disk), e.sizes()),
            }
        }
        "t2update" => {
            let t2 = e.t2.get_or_insert_with(|| Trie::new(Hash::ZERO, e.db.clone()).unwrap());
            err_str(t2.try_update(&unhx(f[1]), &unhx(f[2])))
        }
        "t2commit" => {
            let h = e.t2.as_mut().unwrap().commit(None);
            e.last2 = h;
            hex0x(&h)
        }
        "xref" => {
            e.db.reference(e.last2, e.last);
            e.sizes()
        }
        "ref" => {
            e.db.reference(e.last, Hash::ZERO);
            e.sizes()
        }
        "deref" => {
            e.db.dereference(e.last);
            e.sizes()
        }
        "nodes" => {
            let mut hs = e.db.nodes();
            hs.sort_by(|a, b| a.0.cmp(&b.0));
            let mut d = Digest::new();
            for h in &hs {
                d.add(&[&h.0]);
            }
            format!("{} {}", hs.len(), d.sum())
        }
        "dbnode" => {
            let h = Hash::from_slice(&unhx(f[1]));
            match e.db.node(&h) {
                Ok(b) => hx(&b),
                Err(err) => format!("err={}", err),
            }
        }
        "iter" => {
            let mut d = Digest::new();
            let mut n = 0;
            let start = unhx(f[1]);
            let mut it = Iterator::new(e.node_iterator(&start));
            while it.next() {
                d.add(&[&it.key, &it.value]);
                n += 1;
            }
            let err = match &it.err {
                None => "<nil>".to_string(),
                Some(e) => e.to_string(),
            };
            format!("{} {} {}", n, d.sum(), err)
        }
        "nodeiter" => {
            let mut d = Digest::new();
            let mut n = 0;
            let start = unhx(f[1]);
            let mut it = e.node_iterator(&start);
            let mut i = 0;
            while it.next(i % 3 != 0) {
                d.add(&[it.path(), &it.hash().0, &it.parent().0]);
                if it.leaf() {
                    d.add(&[&it.leaf_key(), it.leaf_blob()]);
                    for p in it.leaf_proof() {
                        d.add(&[&p]);
                    }
                }
                n += 1;
                i += 1;
            }
            let err = match it.error() {
                None => "<nil>".to_string(),
                Some(e) => e.to_string(),
            };
            format!("{} {} {}", n, d.sum(), err)
        }
        "getnode" => match e.try_get_node(&unhx(f[1])) {
            Ok((b, n)) => format!("{} n={}", hx(&b.unwrap_or_default()), n),
            Err((n, err)) => format!("err={} n={}", err, n),
        },
        "getkey" => {
            let Tr::Secure(t) = &e.tr else { panic!("getkey on a plain trie") };
            match t.get_key(&keccak256(&unhx(f[1])).0) {
                None => "nil".into(),
                Some(k) => hx(&k),
            }
        }
        "prove" => {
            let proof = MemoryDb::new();
            let key = unhx(f[1]);
            if let Err(err) = e.prove(&key, &proof) {
                return format!("err={}", err);
            }
            let vkey = if e.secure { keccak256(&key).0.to_vec() } else { key };
            let root = e.hash();
            let (vs, es) = match verify_proof(root, &vkey, &proof) {
                Ok(Some(v)) => (hx(&v), "ok".to_string()),
                Ok(None) => ("nil".to_string(), "ok".to_string()),
                Err(err) => ("nil".to_string(), format!("err={}", err)),
            };
            format!("{} v={} {}", disk_digest(&proof), vs, es)
        }
        "rangeproof" => {
            let ls = e.leaves();
            if ls.is_empty() {
                return "empty".into();
            }
            let s: usize = f[1].parse().unwrap();
            let en: usize = f[2].parse().unwrap();
            let s = s % ls.len();
            let en = s + 1 + en % (ls.len() - s);
            let mode = f[3];
            let (mut keys, mut vals): (Vec<Vec<u8>>, Vec<Vec<u8>>) = ls[s..en].iter().cloned().unzip();
            let proof = MemoryDb::new();
            let (mut first, mut last) = (keys[0].clone(), keys[keys.len() - 1].clone());
            match mode {
                "nonex" => {
                    first = decrese(&first);
                    last = increse(&last);
                }
                "fullnil" => {
                    (keys, vals) = ls.iter().cloned().unzip();
                    first = keys[0].clone();
                    last = keys[keys.len() - 1].clone();
                }
                _ => {}
            }
            if mode != "fullnil" {
                let _ = e.prove(&first, &proof);
                let _ = e.prove(&last, &proof);
            }
            match mode {
                "badval" => {
                    let m = vals.len() / 2;
                    vals[m].insert(0, 0xee);
                }
                "badkey" => {
                    let m = keys.len() / 2;
                    keys[m].push(0x01);
                }
                "gap" if keys.len() > 2 => {
                    let m = keys.len() / 2;
                    keys.remove(m);
                    vals.remove(m);
                }
                "nilval" => {
                    let m = vals.len() / 2;
                    vals[m] = vec![];
                }
                _ => {}
            }
            let root = e.hash();
            let pdb: Option<&dyn KeyValueReader> = if mode == "fullnil" { None } else { Some(&proof) };
            match verify_range_proof(root, &first, &last, &keys, &vals, pdb) {
                Ok(more) => format!("more={}", more),
                Err(err) => format!("err={}", err),
            }
        }
        "stack" => {
            let ls = e.leaves();
            let sp = Arc::new(Sponge(Mutex::new(Digest::new())));
            let mut st = StackTrie::new(Some(sp.clone()));
            let half = ls.len() / 2;
            for (i, (k, v)) in ls.iter().enumerate() {
                if i == half {
                    let blob = st.marshal_binary();
                    st = StackTrie::new_from_binary(&blob, Some(sp.clone())).unwrap();
                }
                st.try_update(k, v);
            }
            let root = match st.commit() {
                Ok(r) => r,
                Err(err) => return format!("err={}", err),
            };
            let d = std::mem::replace(&mut *sp.0.lock().unwrap(), Digest::new());
            format!("{} {}", hex0x(&root), d.sum())
        }
        "stackser" => {
            let ls = e.leaves();
            let mut st = StackTrie::new(None);
            let mut d = Digest::new();
            for (k, v) in &ls {
                st.try_update(k, v);
                d.add(&[&st.marshal_binary()]);
            }
            format!("{} {}", hex0x(&st.hash()), d.sum())
        }
        "snap" => {
            e.snaps.push(e.last);
            format!("snap{}", e.snaps.len() - 1)
        }
        "diff" | "union" => {
            let i: usize = f[1].parse().unwrap();
            let j: usize = f[2].parse().unwrap();
            let mut ta = match Trie::new(e.snaps[i], e.db.clone()) {
                Ok(t) => t,
                Err(err) => return format!("err={}", err),
            };
            let mut tb = match Trie::new(e.snaps[j], e.db.clone()) {
                Ok(t) => t,
                Err(err) => return format!("err={}", err),
            };
            let it: Box<dyn NodeIterator> = if op == "diff" {
                new_difference_iterator(ta.node_iterator(&[]), tb.node_iterator(&[])).0
            } else {
                new_union_iterator(vec![ta.node_iterator(&[]), tb.node_iterator(&[])]).0
            };
            let mut d = Digest::new();
            let mut n = 0;
            let mut li = Iterator::new(it);
            while li.next() {
                d.add(&[&li.key, &li.value]);
                n += 1;
            }
            format!("{} {}", n, d.sum())
        }
        "sync" => {
            let count: usize = f[1].parse().unwrap();
            let bypath = f[2] == "1";
            let dst = Arc::new(MemoryDb::new());
            let mut sched = TrieSync::new(e.last, dst.clone(), None, None);
            let mut d = Digest::new();
            let mut rounds = 0;
            while sched.pending() > 0 {
                let (nodes, paths, codes) = sched.missing(count);
                let mut results = Vec::new();
                for (i, h) in nodes.iter().enumerate() {
                    d.add(&[&h.0]);
                    for p in &paths[i] {
                        d.add(&[p]);
                    }
                    let data = if bypath {
                        match e.try_get_node(&paths[i][0]) {
                            Ok((data, _)) => data.unwrap_or_default(),
                            Err((_, err)) => return format!("err={}", err),
                        }
                    } else {
                        match e.db.node(h) {
                            Ok(b) => b,
                            Err(err) => return format!("err={}", err),
                        }
                    };
                    results.push(SyncResult { hash: *h, data });
                }
                for h in &codes {
                    d.add(&[&h.0]);
                    match e.db.node(h) {
                        Ok(data) => results.push(SyncResult { hash: *h, data }),
                        Err(err) => return format!("err={}", err),
                    }
                }
                for r in results {
                    if let Err(err) = sched.process(r) {
                        return format!("err={}", err);
                    }
                }
                let b = dst.new_batch();
                if let Err(err) = sched.commit_batch(&*b) {
                    return format!("err={}", err);
                }
                b.write().unwrap();
                rounds += 1;
            }
            format!("{} {} {}", rounds, d.sum(), disk_digest(&*dst))
        }
        other => panic!("unknown op {other}"),
    }
}

// ---------------------------------------------------------------------------------------------
// script generation

struct Gen {
    r: Rand,
    keys: Vec<Vec<u8>>,
    fixed32: bool,
    secure: bool,
    ops: Vec<String>,
    /// the `new` line that recreates the environment
    new_line: String,
    snaps: usize,
}

impl Gen {
    fn key(&mut self) -> Vec<u8> {
        if self.keys.len() >= 2 && self.r.intn(100) < 70 {
            let i = self.r.intn(self.keys.len());
            return self.keys[i].clone();
        }
        let n = if self.fixed32 { 32 } else { self.r.intn(40) };
        let mut k = self.r.bytes(n);
        if !self.fixed32 && self.r.intn(4) == 0 && !self.keys.is_empty() {
            // share a long prefix with an existing key, to build deep extension nodes
            let base = self.keys[self.r.intn(self.keys.len())].clone();
            let cut = self.r.intn(base.len() + 1);
            let mut nk = base[..cut].to_vec();
            nk.extend_from_slice(&k[..k.len().min(3)]);
            k = nk;
        } else if self.fixed32 && self.r.intn(4) == 0 && !self.keys.is_empty() {
            let base = self.keys[self.r.intn(self.keys.len())].clone();
            let cut = self.r.intn(32);
            k[..cut].copy_from_slice(&base[..cut]);
        }
        self.keys.push(k.clone());
        k
    }

    fn value(&mut self) -> Vec<u8> {
        let n = match self.r.intn(4) {
            0 => 1 + self.r.intn(3),
            1 => 1 + self.r.intn(40),
            2 => 30 + self.r.intn(4),
            _ => 1 + self.r.intn(120),
        };
        self.r.bytes(n)
    }

    fn push(&mut self, s: String) {
        let deref = s == "deref";
        self.ops.push(s);
        if deref {
            // The dereferenced root is gone from memory (and was never on disk): continue in a
            // fresh environment, reopening it would fail the same way in Go and Rust but waste
            // the rest of the script.
            self.ops.push("nodes".into());
            self.ops.push(self.new_line.clone());
            self.snaps = 0;
        }
    }

    fn mutation(&mut self) {
        match self.r.intn(100) {
            0..=54 => {
                let (k, v) = (self.key(), self.value());
                self.push(format!("update {} {}", hx(&k), hx(&v)));
            }
            55..=69 => {
                let k = self.key();
                self.push(format!("delete {}", hx(&k)));
            }
            70..=79 => {
                let k = self.key();
                self.push(format!("get {}", hx(&k)));
            }
            80..=83 => self.push("hash".into()),
            84..=89 => self.push("commit".into()),
            90..=92 => self.push("reset".into()),
            93..=95 => self.push("commitcb".into()),
            _ => {
                if self.secure {
                    let k = self.key();
                    self.push(format!("getkey {}", hx(&k)));
                } else {
                    let k = self.key();
                    self.push(format!("getnode {}", hx(&compact(&k))));
                }
            }
        }
    }

    fn checks(&mut self) {
        // read-only observations of the current state
        self.push("hash".into());
        self.push("iter -".into());
        let k = self.key();
        self.push(format!("iter {}", hx(&k)));
        self.push("nodeiter -".into());
        let k = self.key();
        self.push(format!("nodeiter {}", hx(&k)));
        for _ in 0..4 {
            let k = self.key();
            self.push(format!("prove {}", hx(&k)));
        }
        let k = self.key();
        self.push(format!("getnode {}", hx(&compact(&k[..k.len().min(3)]))));
        self.push("nodes".into());
        if !self.secure {
            for mode in ["ok", "nonex", "fullnil", "badval", "badkey", "gap", "nilval"] {
                let (a, b) = (self.r.intn(1000), self.r.intn(1000));
                self.push(format!("rangeproof {a} {b} {mode}"));
            }
        }
        if self.fixed32 {
            self.push("stack".into());
            self.push("stackser".into());
        }
    }

    fn db_phase(&mut self) {
        // Exercises the memory database: the trie is committed into it, then referenced,
        // flushed partially, committed and dereferenced.
        self.push("commit".into());
        match self.r.intn(7) {
            5 | 6 => {
                // an account-trie like root referencing the root of a second trie
                let n = 1 + self.r.intn(6);
                for _ in 0..n {
                    let (k, v) = (self.key(), self.value());
                    self.push(format!("t2update {} {}", hx(&k), hx(&v)));
                }
                self.push("t2commit".into());
                let (k, v) = (self.key(), self.value());
                self.push(format!("update {} {}", hx(&k), hx(&v)));
                self.push("commit".into());
                self.push("xref".into());
                self.push("nodes".into());
                match self.r.intn(3) {
                    0 => self.push("dbcommit".into()),
                    1 => {
                        let lim = self.r.intn(3000);
                        self.push(format!("cap {lim}"));
                    }
                    _ => {
                        self.push("ref".into());
                        self.push("deref".into());
                    }
                }
                self.push("nodes".into());
            }
            0 => {
                self.push("ref".into());
                self.push("nodes".into());
                let lim = self.r.intn(2000);
                self.push(format!("cap {lim}"));
                self.push("dbcommit".into());
            }
            1 => {
                self.push("ref".into());
                self.push("deref".into());
                self.push("nodes".into());
            }
            2 => self.push("dbcommitcb".into()),
            3 => {
                self.push("cap 0".into());
                self.push("nodes".into());
            }
            _ => self.push("dbcommit".into()),
        }
        self.push("reset".into());
    }
}

fn compact(hexkeybytes: &[u8]) -> Vec<u8> {
    // a compact encoded (odd or even) path built from raw bytes: even length, no terminator
    let mut out = vec![0u8];
    out.extend_from_slice(hexkeybytes);
    out
}

fn gen_script(seed: i64, secure: bool, fixed32: bool, cache: usize, preimages: bool) -> Vec<String> {
    let new_line = format!("new {} {} {}", if secure { "secure" } else { "trie" }, cache, preimages as u8);
    let mut g = Gen { r: Rand::new(seed), keys: vec![], fixed32, secure, ops: vec![], new_line: new_line.clone(), snaps: 0 };
    g.push(new_line);
    let rounds = 3 + g.r.intn(5);
    for _ in 0..rounds {
        let n = 5 + g.r.intn(60);
        for _ in 0..n {
            g.mutation();
        }
        g.checks();
        match g.r.intn(3) {
            0 => g.db_phase(),
            1 if !secure || true => {
                g.push("commit".into());
                g.push("snap".into());
                g.snaps += 1;
            }
            _ => {}
        }
    }
    g.push("commit".into());
    g.checks();
    g.push("dbcommit".into());
    g.push("nodes".into());
    for (count, bypath) in [(1, 0), (7, 0), (100, 0), (1, 1), (50, 1)] {
        g.push(format!("sync {count} {bypath}"));
    }
    if g.snaps >= 2 {
        g.push("diff 0 1".into());
        g.push("union 0 1".into());
        g.push("diff 1 0".into());
    }
    g.ops
}

static PANICKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn diff_one(name: &str, script: Vec<String>) {
    let want = run_oracle(&script);
    let got = run_rust(&script);
    assert_eq!(want.len(), script.len(), "{name}: oracle printed {} lines for {} ops", want.len(), script.len());
    for i in 0..script.len() {
        assert!(i < got.len(), "{name}: line {i}: `{}`: rust stopped early, go: {}", script[i], want[i]);
        assert_eq!(got[i], want[i], "{name}: line {i}: `{}`", script[i]);
        if got[i] == "panic" {
            PANICKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            eprintln!("{name}: matching panic at line {i}: `{}`", script[i].chars().take(40).collect::<String>());
            return;
        }
    }
}

#[test]
fn go_differential_plain_trie_var_keys() {
    for seed in 0..150 {
        diff_one(&format!("plain/var/{seed}"), gen_script(seed, false, false, 0, true));
    }
    let p = PANICKED.load(std::sync::atomic::Ordering::SeqCst);
    eprintln!("scripts ending in a (matching) panic: {p}/150");
    assert!(p <= 15, "too many scripts end in a panic ({p}/150): the generator wastes coverage");
}

#[test]
fn go_differential_plain_trie_fixed_keys() {
    for seed in 1000..1150 {
        diff_one(&format!("plain/fixed/{seed}"), gen_script(seed, false, true, 0, true));
    }
}

#[test]
fn go_differential_secure_trie() {
    for seed in 2000..2150 {
        diff_one(&format!("secure/{seed}"), gen_script(seed, true, seed % 2 == 0, (seed % 3) as usize, seed % 4 != 0));
    }
}

#[test]
fn go_differential_clean_cache() {
    for seed in 3000..3060 {
        diff_one(&format!("cache/{seed}"), gen_script(seed, false, true, 1, true));
    }
}

#[test]
fn go_differential_accounts_commit_sequence() {
    // 5000 random 32 byte keys with 1..100 byte values; commit, flush, sync.
    let mut g = Gen { r: Rand::new(777), keys: vec![], fixed32: true, secure: false, ops: vec![], new_line: "new trie 0 1".into(), snaps: 0 };
    g.push("new trie 0 1".into());
    for _ in 0..5000 {
        let (k, v) = (g.key(), g.value());
        g.push(format!("update {} {}", hx(&k), hx(&v)));
    }
    g.push("commitcb".into());
    g.push("ref".into());
    g.push("dbcommitcb".into());
    g.push("reset".into());
    g.checks();
    for _ in 0..1500 {
        let k = g.key();
        g.push(format!("delete {}", hx(&k)));
    }
    g.push("commit".into());
    g.push("dbcommit".into());
    g.checks();
    for (count, bypath) in [(1, 0), (64, 0), (64, 1)] {
        g.push(format!("sync {count} {bypath}"));
    }
    diff_one("accounts", g.ops);
}

// keep BTreeMap import used for potential debugging helpers
#[allow(dead_code)]
fn _unused(_: BTreeMap<u8, u8>) {}

/// Debug aid: `TRIE_SCRIPT=<file> cargo test --test go_diff -- --ignored custom --nocapture`
/// runs a script through both implementations and prints both outputs side by side.
#[test]
#[ignore = "debug aid, needs TRIE_SCRIPT"]
fn go_differential_custom() {
    let path = std::env::var("TRIE_SCRIPT").expect("TRIE_SCRIPT");
    let script: Vec<String> = std::fs::read_to_string(path).unwrap().lines().map(String::from).collect();
    let want = run_oracle(&script);
    let got = run_rust(&script);
    for i in 0..script.len() {
        println!("{}\n  go:   {}\n  rust: {}", script[i], want[i], got[i]);
    }
}

#[test]
#[ignore = "debug aid"]
fn go_differential_dump() {
    let seed: i64 = std::env::var("SEED").unwrap().parse().unwrap();
    let script = gen_script(seed, false, false, 0, true);
    let want = run_oracle(&script);
    for (i, l) in script.iter().enumerate() {
        println!("{i}: {} => {}", l.chars().take(60).collect::<String>(), want[i]);
    }
}
