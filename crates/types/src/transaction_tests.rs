//! Port of `transaction_test.go`, `transaction_signing_test.go`,
//! `transaction_signing_quorum_test.go` and `transaction_signing_quorum_private_test.go`.

use crate::*;
use quorum_common::{hexutil, Address, Hash, U256};
use quorum_crypto::PrivateKey;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn hex(s: &str) -> Vec<u8> {
    hexutil::from_hex_lossy(s)
}
fn addr(s: &str) -> Address {
    Address::from_hex_lossy(s)
}
fn hash(s: &str) -> Hash {
    Hash::from_hex_lossy(s)
}
fn u(v: u64) -> U256 {
    U256::from(v)
}

fn test_addr() -> Address {
    addr("b94f5374fce5edbc8e2a8697c15331677e6ebf0b")
}

fn empty_tx() -> Transaction {
    Transaction::new_transaction(0, addr("095e7baea6a6c7c4c2dfeb977efac326af552d87"), u(0), 0, u(0), vec![])
}

const SIG: &str = "98ff921201554726367d2be8c804a7ff89ccf285ebc57dff8ae4c44b9c19ac4a8887321be575c8095f789dd4c743dfe42c1820f9231f98a962b210e3ac2452a301";

fn rightvrs_tx() -> Transaction {
    Transaction::new_transaction(3, test_addr(), u(10), 2000, u(1), hex("5544")).with_signature(&HomesteadSigner, &hex(SIG)).unwrap()
}

fn rightvrs_tx2() -> Transaction {
    Transaction::new_transaction(3, test_addr(), u(10), 2000, u(0), hex("5544")).with_signature(&HomesteadSigner, &hex(SIG)).unwrap()
}

fn empty_eip2718_tx() -> Transaction {
    Transaction::new(AccessListTx {
        chain_id: u(1),
        nonce: 3,
        to: Some(test_addr()),
        value: u(10),
        gas: 25000,
        gas_price: u(1),
        data: hex("5544"),
        ..Default::default()
    })
}

fn signed_eip2718_tx() -> Transaction {
    empty_eip2718_tx()
        .with_signature(
            &EIP2930Signer::new(Some(u(1))),
            &hex("c9519f4f2b30335884581971573fadf60c6204f59a911df35ee8a540456b266032f1e8e2c5dd761f9e4f88f41c8310aeaba26a8bfcdacfedfa12ec3862d3752101"),
        )
        .unwrap()
}

fn default_test_key() -> (PrivateKey, Address) {
    let key = quorum_crypto::hex_to_ecdsa("45a915e4d060149eb4365960e6a7a45f334393093061116b197e3240065ff2d8").unwrap();
    let a = quorum_crypto::pubkey_to_address(&key.public_key());
    (key, a)
}

#[test]
fn decode_empty_typed_tx() {
    let input = [0x80u8];
    let mut b = &input[..];
    let err = Transaction::decode_rlp(&mut b).unwrap_err();
    assert_eq!(err, Error::EmptyTypedTx);
}

#[test]
fn transaction_sig_hash() {
    let homestead = HomesteadSigner;
    assert_eq!(homestead.hash(&empty_tx()), hash("c775b99e7ad12f50d819fcd602390467e28141316969f4b57f0626f74fe3b386"));
    assert_eq!(homestead.hash(&rightvrs_tx()), hash("fe7a79529ed5f7c3375d06b26b186a8644e0e16c373d7a12be41c62d6042b77a"));
}

#[test]
fn transaction_encode() {
    let txb = quorum_rlp::encode(&rightvrs_tx());
    let should = hex("f86103018207d094b94f5374fce5edbc8e2a8697c15331677e6ebf0b0a8255441ca098ff921201554726367d2be8c804a7ff89ccf285ebc57dff8ae4c44b9c19ac4aa08887321be575c8095f789dd4c743dfe42c1820f9231f98a962b210e3ac2452a3");
    assert_eq!(txb, should);
    // Quorum
    let txb = quorum_rlp::encode(&rightvrs_tx2());
    let should = hex("f86103808207d094b94f5374fce5edbc8e2a8697c15331677e6ebf0b0a8255441ca098ff921201554726367d2be8c804a7ff89ccf285ebc57dff8ae4c44b9c19ac4aa08887321be575c8095f789dd4c743dfe42c1820f9231f98a962b210e3ac2452a3");
    assert_eq!(txb, should);
}

#[test]
fn eip2718_transaction_sig_hash() {
    let s = EIP2930Signer::new(Some(u(1)));
    let want = hash("49b486f0ec0a60dfbbca2d30cb07c9e8ffb2a2ff41f29a1ab6737475f6ff69f3");
    assert_eq!(s.hash(&empty_eip2718_tx()), want);
    assert_eq!(s.hash(&signed_eip2718_tx()), want);
}

#[test]
fn eip2930_signer() {
    let key = quorum_crypto::hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
    let key_addr = quorum_crypto::pubkey_to_address(&key.public_key());
    let signer1 = EIP2930Signer::new(Some(u(1)));
    let signer2 = EIP2930Signer::new(Some(u(2)));
    let tx0 = Transaction::new(AccessListTx { nonce: 1, ..Default::default() });
    let tx1 = Transaction::new(AccessListTx { chain_id: u(1), nonce: 1, ..Default::default() });
    let tx2 = sign_new_tx(&key, &signer2, AccessListTx { chain_id: u(2), nonce: 1, ..Default::default() }).unwrap();

    struct T<'a> {
        tx: &'a Transaction,
        signer: &'a EIP2930Signer,
        want_signer_hash: &'static str,
        want_sender_err: Option<Error>,
        want_sign_err: Option<Error>,
        want_hash: Option<&'static str>,
    }
    let tests = [
        T {
            tx: &tx0,
            signer: &signer1,
            want_signer_hash: "846ad7672f2a3a40c1f959cd4a8ad21786d620077084d84c8d7c077714caa139",
            want_sender_err: Some(Error::InvalidChainId),
            want_sign_err: None,
            want_hash: Some("1ccd12d8bbdb96ea391af49a35ab641e219b2dd638dea375f2bc94dd290f2549"),
        },
        T {
            tx: &tx1,
            signer: &signer1,
            want_signer_hash: "846ad7672f2a3a40c1f959cd4a8ad21786d620077084d84c8d7c077714caa139",
            want_sender_err: Some(Error::InvalidSig),
            want_sign_err: None,
            want_hash: Some("1ccd12d8bbdb96ea391af49a35ab641e219b2dd638dea375f2bc94dd290f2549"),
        },
        T {
            // This checks what happens when trying to sign an unsigned tx for the wrong chain.
            tx: &tx1,
            signer: &signer2,
            want_signer_hash: "367967247499343401261d718ed5aa4c9486583e4d89251afce47f4a33c33362",
            want_sender_err: Some(Error::InvalidChainId),
            want_sign_err: Some(Error::InvalidChainId),
            want_hash: None,
        },
        T {
            // This checks what happens when trying to re-sign a signed tx for the wrong chain.
            tx: &tx2,
            signer: &signer1,
            want_signer_hash: "846ad7672f2a3a40c1f959cd4a8ad21786d620077084d84c8d7c077714caa139",
            want_sender_err: Some(Error::InvalidChainId),
            want_sign_err: Some(Error::InvalidChainId),
            want_hash: None,
        },
    ];
    for (i, t) in tests.iter().enumerate() {
        assert_eq!(t.signer.hash(t.tx), hash(t.want_signer_hash), "test {i}: sig hash");
        match sender(t.signer, t.tx) {
            Ok(a) => {
                assert!(t.want_sender_err.is_none(), "test {i}");
                assert_eq!(a, key_addr, "test {i}");
            }
            Err(e) => assert_eq!(Some(e), t.want_sender_err, "test {i}: sender error"),
        }
        match sign_tx(t.tx, t.signer, &key) {
            Ok(signed) => {
                assert!(t.want_sign_err.is_none(), "test {i}");
                assert_eq!(signed.hash(), hash(t.want_hash.unwrap()), "test {i}: hash after signing");
            }
            Err(e) => assert_eq!(Some(e), t.want_sign_err, "test {i}: sign error"),
        }
    }
}

#[test]
fn eip2718_transaction_encode() {
    // RLP representation
    let have = quorum_rlp::encode(&signed_eip2718_tx());
    let want = hex("b86601f8630103018261a894b94f5374fce5edbc8e2a8697c15331677e6ebf0b0a825544c001a0c9519f4f2b30335884581971573fadf60c6204f59a911df35ee8a540456b2660a032f1e8e2c5dd761f9e4f88f41c8310aeaba26a8bfcdacfedfa12ec3862d37521");
    assert_eq!(have, want);
    // Binary representation
    let have = signed_eip2718_tx().marshal_binary();
    let want = hex("01f8630103018261a894b94f5374fce5edbc8e2a8697c15331677e6ebf0b0a825544c001a0c9519f4f2b30335884581971573fadf60c6204f59a911df35ee8a540456b2660a032f1e8e2c5dd761f9e4f88f41c8310aeaba26a8bfcdacfedfa12ec3862d37521");
    assert_eq!(have, want);
}

fn decode_tx(data: &[u8]) -> Transaction {
    quorum_rlp::decode::<Transaction>(data).unwrap()
}

#[test]
fn recipient_empty() {
    let (_, a) = default_test_key();
    let tx = decode_tx(&hex("f8498080808080011ca09b16de9d5bdee2cf56c28d16275a4da68cd30273e2525f3959f5d62557489921a0372ebd8fb3345f7db7b5a86d42e24d36e983e259b0664ceb8c227ec9af572f3d"));
    assert_eq!(sender(&HomesteadSigner, &tx).unwrap(), a);
}

#[test]
fn recipient_normal() {
    let (_, a) = default_test_key();
    let tx = decode_tx(&hex("f85d80808094000000000000000000000000000000000000000080011ca0527c0d8f5c63f7b9f41324a7c8a563ee1190bcbf0dac8ab446291bdbf32f5c79a0552c4ef0a09a04395074dab9ed34d3fbfb843c2f2546cc30fe89ec143ca94ca6"));
    assert_eq!(sender(&HomesteadSigner, &tx).unwrap(), a);
}

#[test]
fn transaction_price_nonce_sort() {
    let keys: Vec<PrivateKey> = (0..25).map(|_| quorum_crypto::generate_key()).collect();
    let signer = HomesteadSigner;
    let mut groups: HashMap<Address, Transactions> = HashMap::new();
    for (start, key) in keys.iter().enumerate() {
        let a = quorum_crypto::pubkey_to_address(&key.public_key());
        for i in 0..25u64 {
            let tx = sign_tx(
                &Transaction::new_transaction(start as u64 + i, Address::ZERO, u(100), 100, u(start as u64 + i), vec![]),
                &signer,
                key,
            )
            .unwrap();
            groups.entry(a).or_default().push(Arc::new(tx));
        }
    }
    let mut txset = TransactionsByPriceAndNonce::new(Box::new(signer), groups);
    let mut txs: Transactions = Vec::new();
    while let Some(tx) = txset.peek() {
        txs.push(tx.clone());
        txset.shift();
    }
    assert_eq!(txs.len(), 25 * 25);
    for (i, txi) in txs.iter().enumerate() {
        let fromi = sender(&signer, txi).unwrap();
        // Make sure the nonce order is valid
        for txj in &txs[i + 1..] {
            let fromj = sender(&signer, txj).unwrap();
            assert!(!(fromi == fromj && txi.nonce() > txj.nonce()), "invalid nonce ordering");
        }
        // If the next tx has different from account, the price must be lower than the current one
        if i + 1 < txs.len() {
            let next = &txs[i + 1];
            let from_next = sender(&signer, next).unwrap();
            assert!(!(fromi != from_next && txi.gas_price() < next.gas_price()), "invalid gasprice ordering");
        }
    }
}

#[test]
fn transaction_time_sort() {
    let keys: Vec<PrivateKey> = (0..5).map(|_| quorum_crypto::generate_key()).collect();
    let signer = HomesteadSigner;
    let base = Instant::now();
    let mut groups: HashMap<Address, Transactions> = HashMap::new();
    for (start, key) in keys.iter().enumerate() {
        let a = quorum_crypto::pubkey_to_address(&key.public_key());
        let mut tx = sign_tx(&Transaction::new_transaction(0, Address::ZERO, u(100), 100, u(1), vec![]), &signer, key).unwrap();
        tx.time = base + Duration::from_nanos((keys.len() - start) as u64);
        groups.entry(a).or_default().push(Arc::new(tx));
    }
    let mut txset = TransactionsByPriceAndNonce::new(Box::new(signer), groups);
    let mut txs: Transactions = Vec::new();
    while let Some(tx) = txset.peek() {
        txs.push(tx.clone());
        txset.shift();
    }
    assert_eq!(txs.len(), keys.len());
    for i in 0..txs.len() {
        if i + 1 < txs.len() {
            let (txi, next) = (&txs[i], &txs[i + 1]);
            assert!(txi.gas_price() >= next.gas_price());
            // Make sure time order is ascending if the txs have the same gas price
            assert!(!(txi.gas_price() == next.gas_price() && txi.time > next.time), "invalid received time ordering");
        }
    }
}

fn assert_equal(orig: &Transaction, cpy: &Transaction) {
    assert_eq!(orig.hash(), cpy.hash());
    assert_eq!(orig.chain_id(), cpy.chain_id());
    assert_eq!(orig.access_list(), cpy.access_list());
}

#[test]
fn transaction_coding() {
    let key = quorum_crypto::generate_key();
    let signer = EIP2930Signer::new(Some(u(1)));
    let a = addr("0x0000000000000000000000000000000000000001");
    let recipient = addr("095e7baea6a6c7c4c2dfeb977efac326af552d87");
    let accesses = AccessList(vec![AccessTuple { address: a, storage_keys: vec![Hash::ZERO] }]);
    for i in 0..500u64 {
        let txdata: TxData = match i % 5 {
            0 => LegacyTx { nonce: i, to: Some(recipient), gas: 1, gas_price: u(2), data: b"abcdef".to_vec(), ..Default::default() }.into(),
            1 => LegacyTx { nonce: i, gas: 1, gas_price: u(2), data: b"abcdef".to_vec(), ..Default::default() }.into(),
            2 => AccessListTx {
                chain_id: u(1),
                nonce: i,
                to: Some(recipient),
                gas: 123457,
                gas_price: u(10),
                access_list: accesses.clone(),
                data: b"abcdef".to_vec(),
                ..Default::default()
            }
            .into(),
            3 => AccessListTx { chain_id: u(1), nonce: i, to: Some(recipient), gas: 123457, gas_price: u(10), data: b"abcdef".to_vec(), ..Default::default() }.into(),
            _ => AccessListTx { chain_id: u(1), nonce: i, gas: 123457, gas_price: u(10), access_list: accesses.clone(), ..Default::default() }.into(),
        };
        let tx = sign_new_tx(&key, &signer, txdata).unwrap();
        // RLP
        let parsed = Transaction::unmarshal_binary(&tx.marshal_binary()).unwrap();
        assert_equal(&parsed, &tx);
        assert_eq!(parsed.marshal_binary(), tx.marshal_binary());
        // JSON
        let j = serde_json::to_string(&tx).unwrap();
        let parsed: Transaction = serde_json::from_str(&j).unwrap();
        assert_equal(&parsed, &tx);
    }
}

#[test]
fn decode_empty_typed_via_unmarshal_binary() {
    assert_eq!(Transaction::unmarshal_binary(&[]).unwrap_err(), Error::EmptyTypedTx);
    assert_eq!(Transaction::unmarshal_binary(&[0x05, 0xc0]).unwrap_err(), Error::TxTypeNotSupported);
}

#[test]
fn eip155_signing() {
    let key = quorum_crypto::generate_key();
    let a = quorum_crypto::pubkey_to_address(&key.public_key());
    let signer = EIP155Signer::new(Some(u(18)));
    let tx = sign_tx(&Transaction::new_transaction(0, a, u(0), 0, u(0), vec![]), &signer, &key).unwrap();
    assert_eq!(sender(&signer, &tx).unwrap(), a);
}

#[test]
fn eip155_chain_id() {
    let key = quorum_crypto::generate_key();
    let a = quorum_crypto::pubkey_to_address(&key.public_key());
    let signer = EIP155Signer::new(Some(u(18)));
    let tx = sign_tx(&Transaction::new_transaction(0, a, u(0), 0, u(0), vec![]), &signer, &key).unwrap();
    assert!(tx.protected());
    assert_eq!(tx.chain_id(), u(18));

    let tx = Transaction::new_transaction(0, a, u(0), 0, u(0), vec![]);
    let tx = sign_tx(&tx, &HomesteadSigner, &key).unwrap();
    assert!(!tx.protected());
    assert!(tx.chain_id().is_zero());
}

#[test]
fn eip155_signing_vitalik() {
    // chain id 10 vectors, see the Go test.
    let tests = [
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008037a024692193af7d2c93f2b105d8d79f91106c4e44bed054b8056e0cb13d1f48c598a01126dbf7c80423fbd2c8b062812d15ad3144caea7f599eed86a17d17da5e9d5d", "0x5fAA510EB3f838aC398a293b5714ad279f9cECF4"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a0262959a9f060bf3e205e28e046a3331036d7824487c21f9c9a234da7bf8d947da078c0623a89396c1e49eb24c53e38c2cb44d39e82b66d3e5c3216f55883eaa18f", "0xDe6AB723c23bba740410129F9edc952fD6fbced4"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a0ed95916ac3f361c77d91504f7fd9e582926b96f786669356efc5027c96ea59c1a04f8c52b39d3303df7f577b2087f7a550de117f07c3d7eac8d24b2e58fd2cb722", "0x4107c605Be9cFc6C8c625bCB3f762E963472457E"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a0e15270bbd1f981aa17b41dba76c6e244439eab3766ac535cfd914fbe7bd45e56a05cd6920d3ad53c16fbe659450b9ff1e52bb3983998d769db5b10b6d42320e0c1", "0x68B48A376F3158362443Ee0DF16f5C30b4aCE9B7"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a04007e77c19387f9d59d3d9e64f2f1c961d89e76a4478e000bbba436b03605d58a00edc33fe0f5a8598cc70f8ac7c24d9d22580f51a1fe6e52872819c35df6cc955", "0x14Fe11894410453c01485a7e337c3F63fC512d14"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008037a0a45e844857928b7309f5607180680887fd98940aadd4cc21126ecbe55c4f363fa07c67cab2c7a53b09fdea0f07bce9a7cacb5edfacf19539472e17fd286af2dcf4", "0xAa9b8181391561bCe5199c5b1762aa26832EE548"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008037a0745aa5ba54d4b1cf6d264556c75abce97bfd2d07b9864a298ebcb6dc5268667fa04d6224e1036d4820ac36dfe768c3230b0450f657a2b8b459689da069f2c1a383", "0x9d8A62f656a8d1615C1294fd71e9CFb3E4855A4F"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a007d494d57c46ffb9a7d560497751e4f75c10083b1f703b57f155193c34837a07a006f58ebd3d8df59b8d2d8ea484a861592b5c18dc9652075a080758787d2db7ae", "0x5a17650BE84F28Ed583e93E6ed0C99b1D1FC1b34"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008038a0878b3ea61b8135c5f6c6907ea6669fc0f9eb9c90e4b648923498627c4cb8b5b6a02e8de6963a8649f16cadfebf23def96cafd89072ad19ed04c29e5f880e5ede98", "0x0EfbD0bEC0dA8dCc0Ad442A7D337E9CDc2dd6a54"),
        ("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008037a0fa0fd46b84c9d488558da70103960f1c43400b4d92cc9ca37737bd508635acefa01b2b01c2667ce7b48cc3fcfdba75181d097134ae6e57af4b691ba6d5c118d0c1", "0x0E8E18e1A11E6196f6B82426196027d042Fd6812"),
    ];
    let signer = EIP155Signer::new(Some(u(10)));
    for (i, (rlp_hex, want)) in tests.iter().enumerate() {
        let tx = decode_tx(&hex(rlp_hex));
        let from = sender(&signer, &tx).unwrap_or_else(|e| panic!("{i}: {e}"));
        assert_eq!(from, addr(want), "{i}");
    }
}

#[test]
fn chain_id_mismatch() {
    let (key, _) = default_test_key();
    let tx = Transaction::new_transaction(0, Address::ZERO, u(0), 0, u(0), vec![]);
    let tx = sign_tx(&tx, &EIP155Signer::new(Some(u(10))), &key).unwrap();
    assert_eq!(sender(&EIP155Signer::new(Some(u(11))), &tx).unwrap_err(), Error::InvalidChainId);
    assert!(sender(&EIP155Signer::new(Some(u(10))), &tx).is_ok());
}

// ------------------------------------------------------------------------------------ Quorum

const K0V: &str = "25807260602402504536675820444142779248993100028628438487502323668296269534891";
const K1V: &str = "10148397294747000913768625849546502595195728826990639993137198410557736548965";

fn create_key(k: &str) -> PrivateKey {
    let v = U256::from_str_radix(k, 10).unwrap();
    quorum_crypto::to_ecdsa(&v.to_be_bytes::<32>()).unwrap()
}

fn sign_tx_with(key: &PrivateKey, signer: &dyn Signer) -> (Transaction, Address) {
    let a = quorum_crypto::pubkey_to_address(&key.public_key());
    let tx = Transaction::new_transaction(0, a, u(0), 0, u(0), vec![]);
    (sign_tx(&tx, signer, key).unwrap(), a)
}

#[test]
fn sign_quorum_homestead_public() {
    let k0 = create_key(K0V);
    let k1 = create_key(K1V);
    // odd parity should be 27 for Homestead
    let (tx, a) = sign_tx_with(&k1, &HomesteadSigner);
    assert_eq!(tx.raw_signature_values().0, u(27));
    assert_eq!(sender(&HomesteadSigner, &tx).unwrap(), a);
    // even parity should be 28 for Homestead
    let (tx, a) = sign_tx_with(&k0, &HomesteadSigner);
    assert_eq!(tx.raw_signature_values().0, u(28));
    assert_eq!(sender(&HomesteadSigner, &tx).unwrap(), a);
}

#[test]
fn sign_quorum_eip155_public() {
    let k0 = create_key(K0V);
    let k1 = create_key(K1V);
    let chain_id = 2u64;
    let signer = EIP155Signer::new(Some(u(chain_id)));
    let (tx, a) = sign_tx_with(&k0, &signer);
    assert_eq!(tx.raw_signature_values().0, u(chain_id * 2 + 35));
    assert_eq!(sender(&signer, &tx).unwrap(), a);
    assert!(!tx.is_private());
    let (tx, a) = sign_tx_with(&k1, &signer);
    assert_eq!(tx.raw_signature_values().0, u(chain_id * 2 + 36));
    assert_eq!(sender(&signer, &tx).unwrap(), a);
}

#[test]
fn sign_quorum_eip155_fail_public_chain1() {
    let k0 = create_key(K0V);
    let k1 = create_key(K1V);
    let signer = EIP155Signer::new(Some(u(1)));
    let (tx, a) = sign_tx_with(&k0, &signer);
    assert_eq!(tx.raw_signature_values().0, u(37));
    assert!(tx.is_private());
    assert_ne!(sender(&signer, &tx).unwrap_or_default(), a);
    let (tx, a) = sign_tx_with(&k1, &signer);
    assert_eq!(tx.raw_signature_values().0, u(38));
    assert!(tx.is_private());
    assert_ne!(sender(&signer, &tx).unwrap_or_default(), a);
}

#[test]
fn sign_quorum_homestead_eip155_signing_private() {
    let recovery = EIP155Signer::new(Some(u(18)));
    for k in [K0V, K1V] {
        let key = create_key(k);
        let (mut tx, a) = sign_tx_with(&key, &HomesteadSigner);
        // set to privateTX after the initial signing, this explicitly sets the v param.
        tx.set_private();
        assert!(tx.is_private());
        assert_eq!(sender(&recovery, &tx).unwrap(), a);
    }
}

#[test]
fn sign_quorum_homestead_only_private() {
    for k in [K0V, K1V] {
        let key = create_key(k);
        let (mut tx, a) = sign_tx_with(&key, &HomesteadSigner);
        tx.set_private();
        assert!(tx.is_private());
        assert_eq!(sender(&HomesteadSigner, &tx).unwrap(), a);
    }
}

#[test]
fn sign_quorum_eip155_only_private() {
    let signer = EIP155Signer::new(Some(u(0)));
    for k in [K0V, K1V] {
        let key = create_key(k);
        let (mut tx, a) = sign_tx_with(&key, &signer);
        tx.set_private();
        assert!(tx.is_private());
        let from = sender(&signer, &tx).unwrap();
        assert_ne!(from, a, "expected recovery to fail");
    }
}

#[test]
fn quorum_sign_private_quorum() {
    for k in [K0V, K1V] {
        let key = create_key(k);
        let (tx, a) = sign_tx_with(&key, &QuorumPrivateTxSigner);
        assert!(tx.is_private(), "v is {:?}", tx.raw_signature_values().0);
        assert_eq!(sender(&QuorumPrivateTxSigner, &tx).unwrap(), a);
    }
}

#[test]
fn privacy_helpers() {
    let mut tx = Transaction::new_transaction(0, quorum_privacy_precompile_contract_address(), u(0), 0, u(0), vec![]);
    assert!(tx.is_privacy_marker());
    assert!(!tx.is_private());
    tx.set_private();
    assert_eq!(tx.raw_signature_values().0, u(37));
    tx.set_private(); // idempotent
    assert_eq!(tx.raw_signature_values().0, u(37));
    let mut tx2 = tx.clone();
    tx2.set_tx_privacy_metadata(Some(new_tx_privacy_metadata(PRIVACY_FLAG_STATE_VALIDATION)));
    assert_eq!(tx2.privacy_metadata().unwrap().privacy_flag, PRIVACY_FLAG_STATE_VALIDATION);
    assert!(tx.privacy_metadata().is_none());
    assert_eq!(quorum_privacy_precompile_contract_address(), Address::from_slice(&[0x7a]));
}
