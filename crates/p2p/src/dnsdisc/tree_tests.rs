//! Port of `p2p/dnsdisc/tree_test.go`.

use super::error::Error;
use super::tree::*;
use crate::enode::{valid_schemes, Node};
use quorum_crypto::{generate_key, PrivateKey};

pub(crate) fn signing_key_for_testing() -> PrivateKey {
    quorum_crypto::to_ecdsa(&hex::decode("dc599867fc513f8f5e2c2c9c489cde5e71362d1d9ec6e693e0de063236ed1240").unwrap()).unwrap()
}

pub(crate) fn parse_nodes(rec: &[&str]) -> Vec<Node> {
    rec.iter().map(|r| Node::unmarshal_text(r).unwrap()).collect()
}

/// Go `testKeys`.
pub(crate) fn test_keys(n: usize) -> Vec<PrivateKey> {
    (0..n).map(|_| generate_key()).collect()
}

/// Go `testNodes`.
pub(crate) fn test_nodes(keys: &[PrivateKey]) -> Vec<Node> {
    keys.iter()
        .enumerate()
        .map(|(i, key)| {
            let mut record = crate::enr::Record::new();
            record.set_seq(i as u64);
            crate::enode::sign_v4(&mut record, key).unwrap();
            Node::new(valid_schemes(), &record).unwrap()
        })
        .collect()
}

#[test]
fn parse_root_vectors() {
    struct T {
        input: &'static str,
        e: RootEntry,
        err: Option<Error>,
    }
    let tests = vec![
        T {
            input: "enrtree-root:v1 e=TO4Q75OQ2N7DX4EOOR7X66A6OM seq=3 sig=N-YY6UB9xD0hFx1Gmnt7v0RfSxch5tKyry2SRDoLx7B4GfPXagwLxQqyf7gAMvApFn_ORwZQekMWa_pXrcGCtw",
            e: RootEntry::default(),
            err: Some(Error::entry("root", Error::Syntax)),
        },
        T {
            input: "enrtree-root:v1 e=TO4Q75OQ2N7DX4EOOR7X66A6OM l=TO4Q75OQ2N7DX4EOOR7X66A6OM seq=3 sig=N-YY6UB9xD0hFx1Gmnt7v0RfSxch5tKyry2SRDoLx7B4GfPXagwLxQqyf7gAMvApFn_ORwZQekMWa_pXrcGCtw",
            e: RootEntry::default(),
            err: Some(Error::entry("root", Error::InvalidSig)),
        },
        T {
            input: "enrtree-root:v1 e=QFT4PBCRX4XQCV3VUYJ6BTCEPU l=JGUFMSAGI7KZYB3P7IZW4S5Y3A seq=3 sig=3FmXuVwpa8Y7OstZTx9PIb1mt8FrW7VpDOFv4AaGCsZ2EIHmhraWhe4NxYhQDlw5MjeFXYMbJjsPeKlHzmJREQE",
            e: RootEntry {
                eroot: "QFT4PBCRX4XQCV3VUYJ6BTCEPU".into(),
                lroot: "JGUFMSAGI7KZYB3P7IZW4S5Y3A".into(),
                seq: 3,
                sig: hex::decode("dc5997b95c296bc63b3acb594f1f4f21bd66b7c16b5bb5690ce16fe006860ac6761081e686b69685ee0dc588500e5c393237855d831b263b0f78a947ce62511101").unwrap(),
            },
            err: None,
        },
    ];
    for (i, test) in tests.iter().enumerate() {
        let (e, err) = match parse_root(test.input) {
            Ok(e) => (e, None),
            Err(err) => (RootEntry::default(), Some(err)),
        };
        assert_eq!(e, test.e, "test {i}: wrong entry");
        assert_eq!(err, test.err, "test {i}: wrong error");
    }
}

#[test]
fn parse_entry_vectors() {
    let test_enrs = ["enr:-HW4QES8QIeXTYlDzbfr1WEzE-XKY4f8gJFJzjJL-9D7TC9lJb4Z3JPRRz1lP4pL_N_QpT6rGQjAU9Apnc-C1iMP36OAgmlkgnY0iXNlY3AyNTZrMaED5IdwfMxdmR8W37HqSFdQLjDkIwBd4Q_MjxgZifgKSdM"];
    let test_nodes = parse_nodes(&test_enrs);
    let key = signing_key_for_testing();

    let tests: Vec<(&str, Result<Entry, Error>)> = vec![
        // Subtrees:
        ("enrtree-branch:1,2", Err(Error::entry("branch", Error::InvalidChild))),
        ("enrtree-branch:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", Err(Error::entry("branch", Error::InvalidChild))),
        ("enrtree-branch:", Ok(Entry::Branch(BranchEntry::default()))),
        ("enrtree-branch:AAAAAAAAAAAAAAAAAAAA", Ok(Entry::Branch(BranchEntry { children: vec!["AAAAAAAAAAAAAAAAAAAA".into()] }))),
        (
            "enrtree-branch:AAAAAAAAAAAAAAAAAAAA,BBBBBBBBBBBBBBBBBBBB",
            Ok(Entry::Branch(BranchEntry { children: vec!["AAAAAAAAAAAAAAAAAAAA".into(), "BBBBBBBBBBBBBBBBBBBB".into()] })),
        ),
        // Links
        (
            "enrtree://AKPYQIUQIL7PSIACI32J7FGZW56E5FKHEFCCOFHILBIMW3M6LWXS2@nodes.example.org",
            Ok(Entry::Link(LinkEntry {
                str: "AKPYQIUQIL7PSIACI32J7FGZW56E5FKHEFCCOFHILBIMW3M6LWXS2@nodes.example.org".into(),
                domain: "nodes.example.org".into(),
                pubkey: key.public_key(),
            })),
        ),
        ("enrtree://nodes.example.org", Err(Error::entry("link", Error::NoPubkey))),
        ("enrtree://AP62DT7WOTEQZGQZOU474PP3KMEGVTTE7A7NPRXKX3DUD57@nodes.example.org", Err(Error::entry("link", Error::BadPubkey))),
        ("enrtree://AP62DT7WONEQZGQZOU474PP3KMEGVTTE7A7NPRXKX3DUD57TQHGIA@nodes.example.org", Err(Error::entry("link", Error::BadPubkey))),
        // ENRs
        (test_enrs[0], Ok(Entry::Enr(EnrEntry { node: test_nodes[0].clone() }))),
        (
            "enr:-HW4QLZHjM4vZXkbp-5xJoHsKSbE7W39FPC8283X-y8oHcHPTnDDlIlzL5ArvDUlHZVDPgmFASrh7cWgLOLxj4wprRkHgmlkgnY0iXNlY3AyNTZrMaEC3t2jLMhDpCDX5mbSEwDn4L3iUfyXzoO8G28XvjGRkrAg=",
            Err(Error::entry("enr", Error::InvalidEnr)),
        ),
        // Invalid:
        ("", Err(Error::UnknownEntry)),
        ("foo", Err(Error::UnknownEntry)),
        ("enrtree", Err(Error::UnknownEntry)),
        ("enrtree-x=", Err(Error::UnknownEntry)),
    ];
    for (i, (input, want)) in tests.iter().enumerate() {
        let got = parse_entry(input, valid_schemes());
        assert_eq!(&got, want, "test {i}: input {input:?}");
    }
}

#[test]
fn make_tree_vectors() {
    let keys = test_keys(50);
    let nodes = test_nodes(&keys);
    let tree = make_tree(2, &nodes, &[]).unwrap();
    let txt = tree.to_txt("");
    assert!(txt.len() >= nodes.len() + 1, "too few TXT records in output");
}
