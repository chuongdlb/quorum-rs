//! Port of `block_test.go`, `istanbul_test.go` and `hashing_test.go` (the parts that do not
//! need the `trie` package; a reference Merkle-Patricia root builder stands in for it).

use crate::*;
use quorum_common::{hexutil, keccak256, Address, Hash, U256};
use std::sync::Arc;

fn hex(s: &str) -> Vec<u8> {
    hexutil::from_hex_lossy(s)
}
fn u(v: u64) -> U256 {
    U256::from(v)
}

// ---------------------------------------------------------------------- reference trie hasher

fn nibbles(k: &[u8]) -> Vec<u8> {
    k.iter().flat_map(|b| [b >> 4, b & 0xf]).collect()
}

fn hex_prefix(nib: &[u8], leaf: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let flag = if leaf { 2u8 } else { 0 };
    let mut it = nib.iter();
    if nib.len() % 2 == 1 {
        out.push(((flag | 1) << 4) | *it.next().unwrap());
    } else {
        out.push(flag << 4);
    }
    while let (Some(a), Some(b)) = (it.next(), it.next()) {
        out.push((a << 4) | b);
    }
    out
}

fn rlp_str(b: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    quorum_rlp::append_bytes(&mut o, b);
    o
}

fn node_ref(enc: Vec<u8>) -> Vec<u8> {
    if enc.len() < 32 {
        enc
    } else {
        rlp_str(&keccak256(&enc).0)
    }
}

fn build(items: &[(Vec<u8>, Vec<u8>)], depth: usize) -> Vec<u8> {
    let list = |parts: Vec<Vec<u8>>| {
        let mut o = Vec::new();
        quorum_rlp::encode_list(&mut o, |o| parts.iter().for_each(|p| o.extend_from_slice(p)));
        o
    };
    if items.len() == 1 {
        let (k, v) = &items[0];
        return list(vec![rlp_str(&hex_prefix(&k[depth..], true)), rlp_str(v)]);
    }
    // common prefix
    let first = &items[0].0;
    let mut cp = first.len() - depth;
    for (k, _) in &items[1..] {
        let mut n = 0;
        while n < cp && depth + n < k.len() && k[depth + n] == first[depth + n] {
            n += 1;
        }
        cp = cp.min(n);
    }
    if cp > 0 {
        let child = node_ref(build(items, depth + cp));
        return list(vec![rlp_str(&hex_prefix(&first[depth..depth + cp], false)), child]);
    }
    let mut parts = Vec::new();
    for n in 0..16u8 {
        let group: Vec<_> = items.iter().filter(|(k, _)| k.len() > depth && k[depth] == n).cloned().collect();
        parts.push(if group.is_empty() { vec![0x80] } else { node_ref(build(&group, depth + 1)) });
    }
    let val = items.iter().find(|(k, _)| k.len() == depth);
    parts.push(match val {
        Some((_, v)) => rlp_str(v),
        None => vec![0x80],
    });
    list(parts)
}

#[derive(Default)]
pub(crate) struct RefTrie {
    items: Vec<(Vec<u8>, Vec<u8>)>,
}

impl TrieHasher for RefTrie {
    fn reset(&mut self) {
        self.items.clear();
    }
    fn update(&mut self, key: &[u8], value: &[u8]) {
        self.items.push((nibbles(key), value.to_vec()));
    }
    fn hash(&mut self) -> Hash {
        if self.items.is_empty() {
            return EMPTY_ROOT_HASH;
        }
        keccak256(&build(&self.items, 0))
    }
}

/// `testHasher` of block_test.go: keccak over key||value of every update.
#[derive(Default)]
struct TestHasher {
    data: Vec<u8>,
}

impl TrieHasher for TestHasher {
    fn reset(&mut self) {
        self.data.clear();
    }
    fn update(&mut self, key: &[u8], value: &[u8]) {
        self.data.extend_from_slice(key);
        self.data.extend_from_slice(value);
    }
    fn hash(&mut self) -> Hash {
        keccak256(&self.data)
    }
}

// ------------------------------------------------------------------------------------ blocks

#[test]
fn block_encoding() {
    let block_enc = hex("f90260f901f9a083cafc574e1f51ba9dc0568fc617a08ea2429fb384059c972f13b19fa1c8dd55a01dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347948888f1f195afa192cfee860698584c030f4c9db1a0ef1552a40b7165c3cd773806b9e0c165b75356e0314bf0706f279c729f51e017a05fe50b260da6308036625b850b5d6ced6d0a9f814c0688bc91ffb7b7a3a54b67a0bc37d79753ad738a6dac4921e57392f145d8887476de3f783dfa7edae9283e52b90100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008302000001832fefd8825208845506eb0780a0bd4472abb6659ebe3ee06ee4d7b72a00a9f4d001caca51342001075469aff49888a13a5a8c8f2bb1c4f861f85f800a82c35094095e7baea6a6c7c4c2dfeb977efac326af552d870a801ba09bea4c4daac7c7c52e093e6a4c35dbbcf8856f1af7b059ba20253e70848d094fa08a8fae537ce25ed8cb5af9adac3f141af69bd515bd2ba031522df09b97dd72b1c0");
    let block: Block = quorum_rlp::decode(&block_enc).unwrap();
    assert_eq!(block.difficulty(), u(131072));
    assert_eq!(block.gas_limit(), 3141592);
    assert_eq!(block.gas_used(), 21000);
    assert_eq!(block.coinbase(), Address::from_hex_lossy("8888f1f195afa192cfee860698584c030f4c9db1"));
    assert_eq!(block.mix_digest(), Hash::from_hex_lossy("bd4472abb6659ebe3ee06ee4d7b72a00a9f4d001caca51342001075469aff498"));
    assert_eq!(block.root(), Hash::from_hex_lossy("ef1552a40b7165c3cd773806b9e0c165b75356e0314bf0706f279c729f51e017"));
    assert_eq!(block.hash(), Hash::from_hex_lossy("0a5843ac1cb04865017cb35a57b50b07084e5fcee39b5acadade33149f4fff9e"));
    assert_eq!(block.nonce(), 0xa13a5a8c8f2bb1c4);
    assert_eq!(block.time(), 1426516743);
    assert_eq!(block.size(), block_enc.len() as f64);

    let tx1 = Transaction::new_transaction(0, Address::from_hex_lossy("095e7baea6a6c7c4c2dfeb977efac326af552d87"), u(10), 50000, u(10), vec![]);
    let tx1 = tx1
        .with_signature(&HomesteadSigner, &hex("9bea4c4daac7c7c52e093e6a4c35dbbcf8856f1af7b059ba20253e70848d094f8a8fae537ce25ed8cb5af9adac3f141af69bd515bd2ba031522df09b97dd72b100"))
        .unwrap();
    assert_eq!(block.transactions().len(), 1);
    assert_eq!(block.transactions()[0].hash(), tx1.hash());
    assert_eq!(quorum_rlp::encode(&block), block_enc);

    // The derived roots match those committed to by the header (reference trie).
    let rebuilt = Block::new(block.header_ref(), block.transactions(), block.uncles(), &[], &mut RefTrie::default());
    assert_eq!(rebuilt.tx_hash(), block.tx_hash());
    assert_eq!(rebuilt.uncle_hash(), block.uncle_hash());
}

#[test]
fn eip2718_block_encoding() {
    let block_enc = hex("f90319f90211a00000000000000000000000000000000000000000000000000000000000000000a01dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347948888f1f195afa192cfee860698584c030f4c9db1a0ef1552a40b7165c3cd773806b9e0c165b75356e0314bf0706f279c729f51e017a0e6e49996c7ec59f7a23d22b83239a60151512c65613bf84a0d7da336399ebc4aa0cafe75574d59780665a97fbfd11365c7545aa8f1abf4e5e12e8243334ef7286bb901000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000083020000820200832fefd882a410845506eb0796636f6f6c65737420626c6f636b206f6e20636861696ea0bd4472abb6659ebe3ee06ee4d7b72a00a9f4d001caca51342001075469aff49888a13a5a8c8f2bb1c4f90101f85f800a82c35094095e7baea6a6c7c4c2dfeb977efac326af552d870a801ba09bea4c4daac7c7c52e093e6a4c35dbbcf8856f1af7b059ba20253e70848d094fa08a8fae537ce25ed8cb5af9adac3f141af69bd515bd2ba031522df09b97dd72b1b89e01f89b01800a8301e24194095e7baea6a6c7c4c2dfeb977efac326af552d878080f838f7940000000000000000000000000000000000000001e1a0000000000000000000000000000000000000000000000000000000000000000001a03dbacc8d0259f2508625e97fdfc57cd85fdd16e5821bc2c10bdd1a52649e8335a0476e10695b183a87b0aa292a7f4b78ef0c3fbe62aa2c42c84e1d9c3da159ef14c0");
    let block: Block = quorum_rlp::decode(&block_enc).unwrap();
    assert_eq!(block.difficulty(), u(131072));
    assert_eq!(block.gas_limit(), 3141592);
    assert_eq!(block.gas_used(), 42000);
    assert_eq!(block.coinbase(), Address::from_hex_lossy("8888f1f195afa192cfee860698584c030f4c9db1"));
    assert_eq!(block.mix_digest(), Hash::from_hex_lossy("bd4472abb6659ebe3ee06ee4d7b72a00a9f4d001caca51342001075469aff498"));
    assert_eq!(block.root(), Hash::from_hex_lossy("ef1552a40b7165c3cd773806b9e0c165b75356e0314bf0706f279c729f51e017"));
    assert_eq!(block.nonce(), 0xa13a5a8c8f2bb1c4);
    assert_eq!(block.time(), 1426516743);
    assert_eq!(block.size(), block_enc.len() as f64);

    // Create legacy tx.
    let to = Address::from_hex_lossy("095e7baea6a6c7c4c2dfeb977efac326af552d87");
    let tx1 = Transaction::new(LegacyTx { nonce: 0, to: Some(to), value: u(10), gas: 50000, gas_price: u(10), ..Default::default() });
    let sig = hex("9bea4c4daac7c7c52e093e6a4c35dbbcf8856f1af7b059ba20253e70848d094f8a8fae537ce25ed8cb5af9adac3f141af69bd515bd2ba031522df09b97dd72b100");
    let tx1 = tx1.with_signature(&HomesteadSigner, &sig).unwrap();

    // Create ACL tx.
    let addr = Address::from_hex_lossy("0x0000000000000000000000000000000000000001");
    let tx2 = Transaction::new(AccessListTx {
        chain_id: u(1),
        nonce: 0,
        to: Some(to),
        gas: 123457,
        gas_price: u(10),
        access_list: AccessList(vec![AccessTuple { address: addr, storage_keys: vec![Hash::ZERO] }]),
        ..Default::default()
    });
    let sig2 = hex("3dbacc8d0259f2508625e97fdfc57cd85fdd16e5821bc2c10bdd1a52649e8335476e10695b183a87b0aa292a7f4b78ef0c3fbe62aa2c42c84e1d9c3da159ef1401");
    let tx2 = tx2.with_signature(&EIP2930Signer::new(Some(u(1))), &sig2).unwrap();

    assert_eq!(block.transactions().len(), 2);
    assert_eq!(block.transactions()[0].hash(), tx1.hash());
    assert_eq!(block.transactions()[1].hash(), tx2.hash());
    assert_eq!(block.transactions()[1].tx_type(), ACCESS_LIST_TX_TYPE);
    assert_eq!(quorum_rlp::encode(&block), block_enc);

    // The header of this Go test block does not commit to its transactions; the root below is
    // what Go's `DeriveSha(txs, trie.NewStackTrie(nil))` (and the standard trie) produce.
    let rebuilt = Block::new(block.header_ref(), block.transactions(), &[], &[], &mut RefTrie::default());
    assert_eq!(rebuilt.tx_hash(), Hash::from_hex_lossy("3cb6deb616ff113b756d426828b841be06043f4ea00138e977fc3eb290c01443"));
}

#[test]
fn uncle_hash() {
    let h = calc_uncle_hash(&[]);
    assert_eq!(h, Hash::from_hex_lossy("1dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347"));
    assert_eq!(EMPTY_UNCLE_HASH, keccak256(&[0xc0]));
}

#[test]
fn make_bench_block_and_body() {
    let key = quorum_crypto::generate_key();
    let signer = latest_signer(&quorum_params::TEST_CHAIN_CONFIG);
    let mut txs = Vec::new();
    let mut receipts = Vec::new();
    for i in 0..70u64 {
        let tx = Transaction::new_transaction(i, Address::ZERO, U256::from(1u64) << (i as usize), 123457, u(300000), vec![0u8; 100]);
        receipts.push(Receipt::new(&[0u8; 32], false, tx.gas()));
        txs.push(Arc::new(sign_tx(&tx, signer.as_ref(), &key).unwrap()));
    }
    let uncle = |i: u64| Header {
        difficulty: U256::from(11u64).pow(U256::from(11u64)),
        number: u(512),
        gas_limit: 12345678,
        gas_used: 1476322,
        time: 9876543,
        extra: format!("benchmark uncle{i}").into_bytes(),
        ..Default::default()
    };
    let uncles = vec![uncle(0), uncle(1), uncle(2)];
    let header = Header {
        difficulty: U256::from(11u64).pow(U256::from(11u64)),
        number: u(512),
        gas_limit: 12345678,
        gas_used: 1476322,
        time: 9876543,
        extra: b"coolest block on chain".to_vec(),
        ..Default::default()
    };
    let block = Block::new(&header, &txs, &uncles, &receipts, &mut TestHasher::default());
    assert_eq!(block.transactions().len(), 70);
    assert_eq!(block.uncles().len(), 3);
    assert_eq!(block.uncle_hash(), calc_uncle_hash(&uncles));
    assert_ne!(block.tx_hash(), EMPTY_ROOT_HASH);
    assert_ne!(block.receipt_hash(), EMPTY_ROOT_HASH);

    // RLP and body roundtrip
    let enc = quorum_rlp::encode(&block);
    let dec: Block = quorum_rlp::decode(&enc).unwrap();
    assert_eq!(dec.hash(), block.hash());
    assert_eq!(dec.size(), enc.len() as f64);
    let body = dec.body();
    let body2: Body = quorum_rlp::decode(&quorum_rlp::encode(&body)).unwrap();
    assert_eq!(body2.transactions.len(), 70);
    let wb = Block::new_with_header(&header).with_body(&body2.transactions, &body2.uncles);
    assert_eq!(wb.transactions().len(), 70);
    assert!(block.transaction(&txs[3].hash()).is_some());
    assert!(block.transaction(&Hash::ZERO).is_none());
    // WithSeal keeps the body and swaps the header
    let mut sealed = header.clone();
    sealed.nonce = encode_nonce(42);
    assert_eq!(block.with_seal(&sealed).nonce(), 42);
    assert_eq!(block.with_seal(&sealed).transactions().len(), 70);
}

// ----------------------------------------------------------------------------------- header

#[test]
fn header_json_roundtrip_and_sanity() {
    let h = Header {
        parent_hash: Hash([1; 32]),
        uncle_hash: EMPTY_UNCLE_HASH,
        coinbase: Address([2; 20]),
        root: Hash([3; 32]),
        tx_hash: EMPTY_ROOT_HASH,
        receipt_hash: EMPTY_ROOT_HASH,
        difficulty: u(131072),
        number: u(7),
        gas_limit: 8_000_000,
        gas_used: 21000,
        time: 1426516743,
        extra: vec![1, 2, 3],
        mix_digest: Hash([4; 32]),
        nonce: encode_nonce(0xa13a5a8c8f2bb1c4),
        ..Default::default()
    };
    let j = serde_json::to_string(&h).unwrap();
    assert!(j.contains(&format!("\"hash\":\"{}\"", hexutil::encode(&h.hash().0))));
    assert!(j.contains("\"nonce\":\"0xa13a5a8c8f2bb1c4\""));
    let back: Header = serde_json::from_str(&j).unwrap();
    assert_eq!(back, h);
    let e = serde_json::from_str::<Header>("{}").unwrap_err().to_string();
    assert!(e.contains("missing required field 'parentHash' for Header"), "{e}");

    assert!(h.sanity_check().is_ok());
    let mut bad = h.clone();
    bad.number = U256::from(1u64) << 64usize;
    assert_eq!(bad.sanity_check().unwrap_err().to_string(), "too large block number: bitlen 65");
    bad = h.clone();
    bad.difficulty = U256::from(1u64) << 80usize;
    assert_eq!(bad.sanity_check().unwrap_err().to_string(), "too large block difficulty: bitlen 81");
    bad = h.clone();
    bad.extra = vec![0; 100 * 1024 + 1];
    assert_eq!(bad.sanity_check().unwrap_err().to_string(), "too large block extradata: size 102401");
    assert!(h.empty_body() && h.empty_receipts());
    assert_eq!(h.size(), (544 + 3 + (18 + 3) / 8) as f64);
}

// --------------------------------------------------------------------------------- istanbul

#[test]
fn header_hash_istanbul() {
    // 0xcefefd3ade63a5955bca4562ed840b67f39e74df217f7e5f7241a6e9552cca70
    let expected_extra = hex("0x0000000000000000000000000000000000000000000000000000000000000000f89af8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440b8410000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000c0");
    let expected_hash = Hash::from_hex_lossy("0xcefefd3ade63a5955bca4562ed840b67f39e74df217f7e5f7241a6e9552cca70");

    // for istanbul consensus
    let mut header = Header { mix_digest: ISTANBUL_DIGEST, extra: expected_extra.clone(), ..Default::default() };
    assert_eq!(header.hash(), expected_hash);

    // append useless information to extra-data
    let mut unexpected = expected_extra;
    unexpected.extend_from_slice(&[1, 2, 3]);
    header.extra = unexpected;
    assert_eq!(header.hash(), rlp_hash(&header));
}

fn validators() -> Vec<Address> {
    ["0x44add0ec310f115a0e603b2d7db9f067778eaf8a", "0x294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212", "0x6beaaed781d2d2ab6350f5c4566a2c6eaac407a6", "0x8be76812f765c24641ec63dc2852b378aba2b440"]
        .iter()
        .map(|s| Address::from_hex_lossy(s))
        .collect()
}

#[test]
fn extract_to_qbft_extra() {
    let raw = hex("0xf85a80f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440c080c0");
    let h = Header { extra: raw.clone(), ..Default::default() };
    let got = extract_qbft_extra(&h).unwrap();
    assert_eq!(got, QBFTExtra { vanity_data: vec![], validators: validators(), committed_seal: vec![], round: 0, vote: None });
    assert_eq!(quorum_rlp::encode(&got), raw);

    // a vote round trips
    let with_vote = QBFTExtra { vote: Some(ValidatorVote { recipient_address: validators()[0], vote_type: QBFT_AUTH_VOTE }), round: 3, ..got.clone() };
    let enc = quorum_rlp::encode(&with_vote);
    assert_eq!(quorum_rlp::decode::<QBFTExtra>(&enc).unwrap(), with_vote);
    // the drop vote has v=0, encoded as the empty string
    let drop = ValidatorVote { recipient_address: validators()[1], vote_type: QBFT_DROP_VOTE };
    assert_eq!(*quorum_rlp::encode(&drop).last().unwrap(), 0x80);
}

#[test]
fn extract_to_istanbul() {
    let raw = hex("0xf858f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b44080c0");
    let mut extra = vec![0u8; ISTANBUL_EXTRA_VANITY];
    extra.extend_from_slice(&raw);
    let h = Header { extra, ..Default::default() };
    let got = extract_istanbul_extra(&h).unwrap();
    assert_eq!(got, IstanbulExtra { validators: validators(), seal: vec![], committed_seal: vec![] });
    assert_eq!(quorum_rlp::encode(&got), raw);

    // insufficient vanity
    let h = Header { extra: vec![0u8; ISTANBUL_EXTRA_VANITY - 1], ..Default::default() };
    assert_eq!(extract_istanbul_extra(&h).unwrap_err(), Error::InvalidIstanbulHeaderExtra);
    assert_eq!(Error::InvalidIstanbulHeaderExtra.to_string(), "invalid istanbul header extra-data");
}

#[test]
fn filtered_headers() {
    let raw = hex("0xf858f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b44080c0");
    let mut ist = IstanbulExtra { validators: validators(), seal: vec![9; 65], committed_seal: vec![vec![1; 65], vec![2; 65]] };
    let mut extra = vec![7u8; 32];
    extra.extend_from_slice(&quorum_rlp::encode(&ist));
    let h = Header { extra, mix_digest: ISTANBUL_DIGEST, ..Default::default() };
    let keep = istanbul_filtered_header(&h, true).unwrap();
    ist.committed_seal = vec![];
    assert_eq!(extract_istanbul_extra(&keep).unwrap(), ist);
    let drop = istanbul_filtered_header(&h, false).unwrap();
    ist.seal = vec![];
    assert_eq!(extract_istanbul_extra(&drop).unwrap(), ist);
    assert_eq!(&drop.extra[32..], &raw[..]);
    assert_eq!(&drop.extra[..32], &[7u8; 32][..]);
    assert_eq!(filtered_header(&h).unwrap(), keep);
    assert_eq!(h.hash(), rlp_hash(&keep));

    // QBFT headers: round and committed seal are cleared
    let q = QBFTExtra { vanity_data: vec![1; 32], validators: validators(), vote: None, round: 5, committed_seal: vec![vec![3; 65]] };
    let qh = Header { extra: quorum_rlp::encode(&q), mix_digest: ISTANBUL_DIGEST, ..Default::default() };
    let f = qbft_filtered_header(&qh).unwrap();
    let fe = extract_qbft_extra(&f).unwrap();
    assert_eq!((fe.round, fe.committed_seal.len()), (0, 0));
    assert_eq!(filtered_header(&qh).unwrap(), f);
    assert_eq!(qh.hash(), rlp_hash(&f));
    assert_eq!(extract_qbft_extra(&qbft_filtered_header_with_round(&qh, 9).unwrap()).unwrap().round, 9);
    assert_eq!(qh.qbft_hash_with_round_number(9), rlp_hash(&qbft_filtered_header_with_round(&qh, 9).unwrap()));
    // undecodable extra: None, hashed as the empty list
    let bad = Header { extra: vec![1, 2, 3], ..Default::default() };
    assert!(qbft_filtered_header(&bad).is_none());
    assert_eq!(bad.qbft_hash_with_round_number(1), keccak256(&[0xc0]));
    assert!(istanbul_filtered_header(&bad, true).is_none());
}

// ----------------------------------------------------------------------------------- hashing

struct HumanReadable {
    data: String,
}

impl TrieHasher for HumanReadable {
    fn reset(&mut self) {
        self.data.clear();
    }
    fn update(&mut self, k: &[u8], v: &[u8]) {
        self.data.push_str(&format!("{} {}\n", hex::encode(k), hex::encode(v)));
    }
    fn hash(&mut self) -> Hash {
        Hash::ZERO
    }
}

#[test]
fn eip2718_derive_sha() {
    let rlp_data = hex("0xb8a701f8a486796f6c6f763380843b9aca008262d4948a8eafb1cf62bfbeb1741769dae1a9dd479961928080f838f7940000000000000000000000000000000000001337e1a0000000000000000000000000000000000000000000000000000000000000000080a0775101f92dcca278a56bfe4d613428624a1ebfc3cd9e0bcc1de80c41455b9021a06c9deac205afe7b124907d4ba54a9f46161498bd3990b90d175aac12c9a40ee9");
    let exp = "01 01f8a486796f6c6f763380843b9aca008262d4948a8eafb1cf62bfbeb1741769dae1a9dd479961928080f838f7940000000000000000000000000000000000001337e1a0000000000000000000000000000000000000000000000000000000000000000080a0775101f92dcca278a56bfe4d613428624a1ebfc3cd9e0bcc1de80c41455b9021a06c9deac205afe7b124907d4ba54a9f46161498bd3990b90d175aac12c9a40ee9\n80 01f8a486796f6c6f763380843b9aca008262d4948a8eafb1cf62bfbeb1741769dae1a9dd479961928080f838f7940000000000000000000000000000000000001337e1a0000000000000000000000000000000000000000000000000000000000000000080a0775101f92dcca278a56bfe4d613428624a1ebfc3cd9e0bcc1de80c41455b9021a06c9deac205afe7b124907d4ba54a9f46161498bd3990b90d175aac12c9a40ee9\n";
    let t1: Transaction = quorum_rlp::decode(&rlp_data).unwrap();
    let t2: Transaction = quorum_rlp::decode(&rlp_data).unwrap();
    let txs: Vec<Arc<Transaction>> = vec![Arc::new(t1), Arc::new(t2)];
    let mut d = HumanReadable { data: String::new() };
    derive_sha(&txs, &mut d);
    assert_eq!(d.data, exp);
}

struct Flat(Vec<Vec<u8>>);

impl DerivableList for Flat {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.0[i]);
    }
}

#[test]
fn derive_sha_insertion_order_and_empty() {
    // The insertion order is 1..=0x7f, 0, 0x80.. whatever the list length.
    struct Keys(Vec<Vec<u8>>);
    impl TrieHasher for Keys {
        fn reset(&mut self) {
            self.0.clear();
        }
        fn update(&mut self, k: &[u8], _v: &[u8]) {
            self.0.push(k.to_vec());
        }
        fn hash(&mut self) -> Hash {
            Hash::ZERO
        }
    }
    let list = Flat((0..300u32).map(|i| i.to_be_bytes().to_vec()).collect());
    let mut k = Keys(vec![]);
    derive_sha(&list, &mut k);
    let want: Vec<Vec<u8>> = (1..0x80u64).chain([0]).chain(0x80..300).map(|i| quorum_rlp::encode(&i)).collect();
    assert_eq!(k.0, want);
    assert_eq!(derive_sha(&Flat(vec![]), &mut RefTrie::default()), EMPTY_ROOT_HASH);
    // a known single element trie root: key 0x80 -> value "a" (leaf), checked against Go below in the oracle test
}
