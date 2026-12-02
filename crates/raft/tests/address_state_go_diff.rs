//! The Address and snapshot payload RLP (both the legacy IP-only and the hostname layout) and
//! the quorum-raft-state leveldb against the Go code: a verbatim copy of raft/peer.go and
//! raft/snapshot.go in the oracle, goleveldb for the applied index, and the D4 datadir.

mod common;

use common::*;
use quorum_raft::address::{go_ip_string, Address, SnapshotPayload};
use quorum_raft::snap::Snapshotter;
use quorum_raft::state::RaftState;
use quorum_rlp::RawValue;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// `1 + below(n)` random bytes
    fn some_bytes(&mut self, n: u64) -> Vec<u8> {
        let k = 1 + self.below(n) as usize;
        self.bytes(k)
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

fn oracle_batch(lines: &[String]) -> Vec<String> {
    let bin = oracle_bin().expect("oracle disabled");
    let mut child = Command::new(bin).arg("raft-addr").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut input = lines.join("\n");
    input.push('\n');
    // write from a thread: the oracle's stdout pipe fills while we are still writing
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "oracle raft-addr failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().map(|s| s.to_string()).collect()
}

fn hx(b: &[u8]) -> String {
    if b.is_empty() {
        "-".into()
    } else {
        hex_enc(b)
    }
}

fn spec(a: &Address) -> String {
    let rest = if a.rest.is_empty() { "-".to_string() } else { a.rest.iter().map(|r| hex_enc(&r.0)).collect::<Vec<_>>().join(",") };
    format!("{}:{}:{}:{}:{}:{}:{}", a.raft_id, hex_enc(&a.node_id), hx(&a.ip), a.p2p_port, a.raft_port, hx(&a.hostname), rest)
}

fn summary(a: &Address) -> String {
    format!("{},{},{},{}", a.raft_id, a.p2p_port, a.raft_port, hx(&a.hostname))
}

const HOSTS: &[&str] = &[
    "1.2.3.4", "10.0.0.1", "127.0.0.1", "0.0.0.0", "255.255.255.255", "::1", "::", "2001:db8::1", "2001:db8:0:0:1:0:0:1", "::ffff:1.2.3.4",
    "1:2:3:4:5:6:7:8", "1::", "::1.2.3.4", "fe80::1", "1:0:0:2::", "example.com", "node-1.consensys.net", "localhost", "", "256.1.1.1",
    "1.2.3", "01.2.3.4", "[::1]", "1.2.3.4:30303", "::ffff:0:1", "abcd::ef01:2:3", "0:1:0:0:2:0:0:3", "a.b", "ünï.example",
];

fn random_address(r: &mut Rng) -> Address {
    let mut node_id = [0u8; 64];
    node_id.copy_from_slice(&r.bytes(64));
    let hostname: Vec<u8> = match r.below(8) {
        0 => r.some_bytes(12).iter().map(|b| 0x61 + (b % 26)).collect(),
        // arbitrary bytes: Go strings are not required to be UTF-8
        1 => r.some_bytes(12),
        _ => HOSTS[r.below(HOSTS.len() as u64) as usize].as_bytes().to_vec(),
    };
    let rest = if r.below(6) == 0 {
        // rest elements are complete RLP values
        let mut v = vec![RawValue(vec![0x80]), RawValue(quorum_rlp::encode(&7u64))];
        v.truncate(1 + r.below(2) as usize);
        v
    } else {
        Vec::new()
    };
    Address {
        raft_id: [0, 1, 2, 7, 255, 256, 65535][r.below(7) as usize] as u16,
        node_id,
        ip: if r.below(10) == 0 { r.some_bytes(16) } else { Vec::new() },
        p2p_port: [0u16, 21000, 30303, 65535][r.below(4) as usize],
        raft_port: [0u16, 50400, 23000, 65535][r.below(4) as usize],
        hostname,
        rest,
    }
}

#[test]
fn go_ip_string_matches_net_ip() {
    if no_go_oracle() {
        return;
    }
    // decode a legacy address whose ip field is arbitrary bytes and print Go's rendering
    let mut r = Rng(0x1234_5678_9abc_def1);
    let mut lines = Vec::new();
    let mut want = Vec::new();
    let mut lens: Vec<usize> = vec![0, 1, 3, 4, 5, 15, 16, 17];
    for _ in 0..400 {
        lens.push(*[4usize, 16, 16, 16].get(r.below(4) as usize).unwrap());
    }
    for (i, l) in lens.iter().enumerate() {
        let mut ip = r.bytes(*l);
        // bias towards zero runs and v4-mapped forms
        if *l == 16 {
            match i % 4 {
                0 => ip[..10].iter_mut().for_each(|b| *b = 0),
                1 => {
                    ip[..10].iter_mut().for_each(|b| *b = 0);
                    ip[10] = 0xff;
                    ip[11] = 0xff;
                }
                2 => {
                    for k in 0..8 {
                        if r.below(2) == 0 {
                            ip[2 * k] = 0;
                            ip[2 * k + 1] = 0;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            quorum_rlp::Encodable::rlp_append(&1u16, o);
            quorum_rlp::Encodable::rlp_append(&[0u8; 64], o);
            quorum_rlp::append_bytes(o, &ip);
            quorum_rlp::Encodable::rlp_append(&2u16, o);
            quorum_rlp::Encodable::rlp_append(&3u16, o);
        });
        lines.push(format!("addr-dec {}", hex_enc(&out)));
        want.push(go_ip_string(&ip));
    }
    let got = oracle_batch(&lines);
    for (i, g) in got.iter().enumerate() {
        let f: Vec<&str> = g.split(' ').collect();
        assert_eq!(f[0], "ok", "line {}", lines[i]);
        let host_hex = f[2].rsplit(',').next().unwrap();
        let host = if host_hex == "-" { Vec::new() } else { hex_dec(host_hex) };
        assert_eq!(host, want[i].as_bytes(), "ip string of {}", lines[i]);
    }
}

#[test]
fn address_encode_decode_matches_go() {
    if no_go_oracle() {
        return;
    }
    let mut r = Rng(0xdead_beef_cafe_f00d);
    let mut enc_lines = Vec::new();
    let mut addrs = Vec::new();
    for _ in 0..1500 {
        let a = random_address(&mut r);
        enc_lines.push(format!("addr-enc {}", spec(&a)));
        addrs.push(a);
    }
    let go = oracle_batch(&enc_lines);
    let mut dec_lines = Vec::new();
    let mut valid = Vec::new();
    for (i, a) in addrs.iter().enumerate() {
        let mine = hex_enc(&a.to_bytes());
        assert_eq!(go[i], format!("ok {}", mine), "encoding of {:?}", a);
        valid.push(a.to_bytes());
        dec_lines.push(format!("addr-dec {}", mine));
    }
    // decode: valid encodings plus mutated and truncated ones, trailing bytes
    let base = valid.len();
    for i in 0..4000 {
        let mut b = valid[(r.next() as usize) % base].clone();
        match i % 4 {
            0 => {
                let p = r.below(b.len() as u64) as usize;
                b[p] ^= 1 << r.below(8);
            }
            1 => b.truncate(r.below(b.len() as u64) as usize),
            2 => b.extend(r.some_bytes(5)),
            _ => {
                let p = r.below(b.len() as u64) as usize;
                b[p] = r.next() as u8;
            }
        }
        dec_lines.push(format!("addr-dec {}", hx(&b)));
    }
    let go = oracle_batch(&dec_lines);
    for (i, l) in dec_lines.iter().enumerate() {
        let input = hex_dec(l.strip_prefix("addr-dec ").unwrap().replace('-', "").as_str());
        let mine = match Address::from_bytes(&input) {
            Ok(a) => format!("ok {} {}", hex_enc(&a.to_bytes()), summary(&a)),
            Err(_) => "err".to_string(),
        };
        assert_eq!(go[i], mine, "decode of {}", l);
    }
}

#[test]
fn snapshot_payload_matches_go() {
    if no_go_oracle() {
        return;
    }
    let mut r = Rng(0x0123_4567_89ab_cdef);
    let mut enc_lines = Vec::new();
    let mut snaps = Vec::new();
    for i in 0..800 {
        let n = r.below(5) as usize;
        let ip_only = i % 2 == 0;
        let mut addresses = Vec::new();
        for _ in 0..n {
            let mut a = random_address(&mut r);
            if ip_only {
                a.hostname = ["1.2.3.4", "10.0.0.7", "::1", "2001:db8::5"][r.below(4) as usize].as_bytes().to_vec();
            }
            addresses.push(a);
        }
        let mut head = [0u8; 32];
        head.copy_from_slice(&r.bytes(32));
        let removed: Vec<u16> = (0..r.below(4)).map(|_| 1 + r.below(300) as u16).collect();
        let s = SnapshotPayload { addresses, removed_raft_ids: removed, head_block_hash: head };
        let removed_s = if s.removed_raft_ids.is_empty() { "-".to_string() } else { s.removed_raft_ids.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",") };
        let specs: Vec<String> = s.addresses.iter().map(spec).collect();
        enc_lines.push(format!("snap-enc {} {} {}", hex_enc(&s.head_block_hash), removed_s, specs.join(" ")).trim_end().to_string());
        snaps.push(s);
    }
    let go = oracle_batch(&enc_lines);
    let mut dec_lines = Vec::new();
    let mut valid = Vec::new();
    for (i, s) in snaps.iter().enumerate() {
        let mine = s.to_bytes();
        assert_eq!(go[i], format!("ok {}", hex_enc(&mine)), "snapshot encoding {:?}", s);
        dec_lines.push(format!("snap-dec {}", hex_enc(&mine)));
        valid.push(mine);
    }
    for i in 0..4000 {
        let mut b = valid[(r.next() as usize) % valid.len()].clone();
        match i % 4 {
            0 => {
                let p = r.below(b.len() as u64) as usize;
                b[p] ^= 1 << r.below(8);
            }
            1 => b.truncate(r.below(b.len() as u64) as usize),
            2 => b.extend(r.some_bytes(5)),
            _ => {
                let p = r.below(b.len() as u64) as usize;
                b[p] = r.next() as u8;
            }
        }
        dec_lines.push(format!("snap-dec {}", hx(&b)));
    }
    let go = oracle_batch(&dec_lines);
    for (i, l) in dec_lines.iter().enumerate() {
        let input = hex_dec(l.strip_prefix("snap-dec ").unwrap().replace('-', "").as_str());
        let mine = match SnapshotPayload::from_bytes(&input) {
            Ok(s) => {
                let sums: Vec<String> = s.addresses.iter().map(summary).collect();
                format!("ok {} {}", hex_enc(&s.to_bytes()), if sums.is_empty() { "-".to_string() } else { sums.join(";") })
            }
            Err(_) => "err".to_string(),
        };
        assert_eq!(go[i], mine, "snapshot decode of {}", l);
    }
}

#[test]
fn d4_snapshot_payload_is_legacy_format_and_roundtrips() {
    let Some(data) = extract_datadir("D4-raft") else { return };
    let sn = Snapshotter::new(&data.join("raft-snap"));
    let snap = sn.load().expect("D4 has snapshots");
    let payload = snap.data.clone().expect("snapshot data");
    assert_eq!(payload[0], 0xf8, "list header");
    let s = SnapshotPayload::from_bytes(&payload).unwrap();
    assert_eq!(s.addresses.len(), 1);
    assert_eq!(s.addresses[0].raft_id, 1);
    assert_eq!(s.addresses[0].p2p_port, 62150);
    assert_eq!(s.addresses[0].raft_port, 62149);
    assert_eq!(s.addresses[0].hostname, b"127.0.0.1");
    assert_eq!(s.to_bytes(), payload, "Rust re-encodes the Go written payload byte for byte");
    // and the oracle agrees with the decode
    let go = oracle_batch(&[format!("snap-dec {}", hex_enc(&payload))]);
    assert_eq!(go[0], format!("ok {} 1,62150,62149,{}", hex_enc(&payload), hex_enc(b"127.0.0.1")));
}

fn state_get(dir: &std::path::Path) -> String {
    run_oracle(&["state-get", dir.to_str().unwrap()]).trim().to_string()
}

#[test]
fn quorum_raft_state_reads_d4_and_roundtrips_with_go() {
    let Some(data) = extract_datadir("D4-raft") else { return };
    // D4: both read the Go written applied index
    let work = scratch("d4state");
    copy_dir(&data.join("quorum-raft-state"), &work.join("quorum-raft-state"));
    let db = work.join("quorum-raft-state");
    {
        let st = RaftState::open(&db).unwrap();
        assert_eq!(st.load_applied_index().unwrap(), 451);
        st.close().unwrap();
    }
    assert_eq!(state_get(&db), "applied=451 len=8");

    // Rust writes, Go reads
    let fresh_dir = scratch("rsstate");
    let fresh = fresh_dir.join("quorum-raft-state");
    {
        let st = RaftState::open(&fresh).unwrap();
        assert_eq!(st.load_applied_index().unwrap(), 0);
        st.write_applied_index(0x0102_0304_0506_0708).unwrap();
        st.write_applied_index(777).unwrap();
        st.close().unwrap();
    }
    assert_eq!(state_get(&fresh), "applied=777 len=8");
    // Go writes, Rust reads
    run_oracle(&["state-put", fresh.to_str().unwrap(), "123456789012"]);
    {
        let st = RaftState::open(&fresh).unwrap();
        assert_eq!(st.load_applied_index().unwrap(), 123456789012);
        st.close().unwrap();
    }
    // a Go-created database opened by Rust and vice versa for a database Go never closed
    // cleanly is covered by the leveldb crate's own tests
    let _ = Command::new("true").status();
}
