//! Rust side of the rawdb sweep (audit 1). Same output format as `../go/main.go`; the two
//! files must be byte-identical for a copy of the same Go chaindata. Every view is produced
//! with the ported crates' own typed decoders and JSON encoders.
//! Usage: rawdb-sweep CHAINDATA ANCIENT OUT
use quorum_common::{keccak256, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_ethdb::{AncientReader, Iteratee};
use sha2::{Digest, Sha256};
use std::io::Write;

fn j<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|e| format!("ERR:{e}"))
}

fn jt(txs: &[std::sync::Arc<quorum_types::Transaction>]) -> String {
    let v: Vec<&quorum_types::Transaction> = txs.iter().map(|t| &**t).collect();
    j(&v)
}

fn b64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

fn quote(k: &[u8]) -> String {
    // Go strconv.Quote of a byte string: printable UTF-8 runes kept, others escaped
    let mut s = String::from("\"");
    let mut i = 0;
    while i < k.len() {
        let b = k[i];
        let w = match b {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 1,
        };
        if w > 1 && i + w <= k.len() {
            if let Ok(t) = std::str::from_utf8(&k[i..i + w]) {
                let c = t.chars().next().unwrap();
                if !c.is_control() {
                    s.push(c);
                    i += w;
                    continue;
                }
            }
        }
        match b {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            0x20..=0x7e => s.push(b as char),
            0x07 => s.push_str("\\a"),
            0x08 => s.push_str("\\b"),
            0x0c => s.push_str("\\f"),
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            0x0b => s.push_str("\\v"),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
        i += 1;
    }
    s.push('"');
    s
}

fn classify(k: &[u8]) -> String {
    let n = k.len();
    let p = |x: &str| k.starts_with(x.as_bytes());
    let c = if p("h") && n == 41 {
        "header"
    } else if p("h") && n == 42 && k[41] == b't' {
        "td"
    } else if p("h") && n == 10 && k[9] == b'n' {
        "canon"
    } else if p("H") && n == 33 {
        "hnum"
    } else if p("b") && n == 41 {
        "body"
    } else if p("r") && n == 41 {
        "receipts"
    } else if p("l") && n == 33 {
        "txlookup"
    } else if p("c") && n == 33 {
        "code"
    } else if p("a") && n == 33 {
        "snapacct"
    } else if p("o") && n == 65 {
        "snapslot"
    } else if p("secure-key-") && n == 43 {
        "preimage"
    } else if p("ethereum-config-") && n == 48 {
        "config"
    } else if p("PSTP") && n == 36 {
        "psroot"
    } else if p("PSR2PMDR") && n == 40 {
        "extraroot"
    } else if p("Pb") && n == 10 {
        "pbloom"
    } else if p("P") && n == 33 {
        "proot"
    } else if p("B") && n == 43 {
        "bloombits"
    } else if p("iB") {
        "bloomidx"
    } else if p("clique-") && n == 39 {
        "clique"
    } else if n == 32 {
        "trienode"
    } else {
        return format!("named:{}", quote(k));
    };
    c.to_string()
}

fn hash_hex(h: &Hash) -> String {
    format!("0x{}", hex::encode(h.as_bytes()))
}

fn to_hash(v: &[u8]) -> Hash {
    // Go common.BytesToHash: right-aligned, cropped from the left
    let mut out = [0u8; 32];
    let v = if v.len() > 32 { &v[v.len() - 32..] } else { v };
    out[32 - v.len()..].copy_from_slice(v);
    Hash(out)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (dir, anc, out) = (&a[1], &a[2], &a[3]);
    let db = rawdb::new_level_db_database_with_freezer(dir, 128, 128, anc, "", true).expect("open");
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(out).unwrap());
    let genesis = rawdb::read_canonical_hash(&*db, 0);
    let config = rawdb::read_chain_config(&*db, &genesis);
    let mut it = db.new_iterator(&[], &[]);
    while it.next() {
        let (k, v) = (it.key().to_vec(), it.value().to_vec());
        let cls = classify(&k);
        let sum = hex::encode(Sha256::digest(&v));
        let view: String = match cls.as_str() {
            "header" => match quorum_rlp::decode::<quorum_types::Header>(&v) {
                Ok(h) => j(&h),
                Err(_) => "ERR".into(),
            },
            "td" => match quorum_rlp::decode::<U256>(&v) {
                Ok(t) => t.to_string(),
                Err(_) => "ERR".into(),
            },
            "canon" | "proot" | "psroot" | "extraroot" => hash_hex(&to_hash(&v)),
            "hnum" => {
                if v.len() == 8 {
                    u64::from_be_bytes(v[..8].try_into().unwrap()).to_string()
                } else {
                    "ERR".into()
                }
            }
            "body" => match quorum_rlp::decode::<quorum_types::Body>(&v) {
                Ok(b) => format!("{}|{}", jt(&b.transactions), j(&b.uncles)),
                Err(_) => "ERR".into(),
            },
            "receipts" => {
                let num = u64::from_be_bytes(k[1..9].try_into().unwrap());
                j(&rawdb::read_raw_receipts(&*db, &to_hash(&k[9..]), num))
            }
            "txlookup" => match rawdb::read_tx_lookup_entry(&*db, &to_hash(&k[1..])) {
                Some(n) => n.to_string(),
                None => "ERR".into(),
            },
            "snapacct" => match quorum_snapshot::full_account(&v) {
                Ok(acc) => format!(
                    "{{\"Nonce\":{},\"Balance\":{},\"Root\":\"{}\",\"CodeHash\":\"{}\"}}",
                    acc.nonce,
                    acc.balance,
                    b64(&acc.root),
                    b64(&acc.code_hash)
                ),
                Err(_) => "ERR".into(),
            },
            "trienode" => (keccak256(&v).as_bytes() == &k[..]).to_string(),
            "config" => j(&rawdb::read_chain_config(&*db, &to_hash(&k[16..]))),
            _ => "-".into(),
        };
        writeln!(w, "K\t{cls}\t{}\t{sum}\t{view}", hex::encode(&k)).unwrap();
    }
    drop(it);
    let head = rawdb::read_head_block_hash(&*db);
    let hn = rawdb::read_header_number(&*db, &head).expect("head number");
    let frozen = db.ancients().unwrap_or(0);
    writeln!(w, "M\thead\t{hn}\t{}\tfrozen\t{frozen}", hash_hex(&head)).unwrap();
    for n in 0..=hn {
        let h = rawdb::read_canonical_hash(&*db, n);
        let hh = hash_hex(&h);
        writeln!(w, "C\t{n}\t{hh}\theader\t{}", j(&rawdb::read_header(&*db, &h, n))).unwrap();
        let body = rawdb::read_body(&*db, &h, n);
        match &body {
            None => writeln!(w, "C\t{n}\t{hh}\tbody\tnil").unwrap(),
            Some(b) => writeln!(w, "C\t{n}\t{hh}\tbody\t{}|{}", jt(&b.transactions), j(&b.uncles)).unwrap(),
        }
        let td = rawdb::read_td(&*db, &h, n).map_or("<nil>".to_string(), |t| t.to_string());
        writeln!(w, "C\t{n}\t{hh}\ttd\t{td}").unwrap();
        let rs = config.as_ref().and_then(|c| rawdb::read_receipts(&*db, &h, n, c));
        writeln!(w, "C\t{n}\t{hh}\treceipts\t{}", j(&rs)).unwrap();
        if let Some(b) = &body {
            for tx in &b.transactions {
                let th = tx.hash();
                let (bh, bn, idx) = match rawdb::read_transaction(&*db, &th) {
                    Some((_, bh, bn, idx)) => (bh, bn, idx),
                    None => (Hash::default(), 0, 0),
                };
                writeln!(w, "C\t{n}\t{hh}\ttxloc\t{}\t{}\t{bn}\t{idx}", hash_hex(&th), hash_hex(&bh)).unwrap();
            }
        }
    }
    w.flush().unwrap();
}
