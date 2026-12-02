//! Port of `core/state/snapshot/account.go`: the slim account format of the snapshot.

use quorum_common::{Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH, U256};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};

/// Go `Account`: the Ethereum account representation, optimised for the snapshot by omitting
/// the empty root hash and empty code hash (both empty byte strings in the slim format).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    pub root: Vec<u8>,
    pub code_hash: Vec<u8>,
}

impl Encodable for Account {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.nonce.rlp_append(o);
            self.balance.rlp_append(o);
            self.root.rlp_append(o);
            self.code_hash.rlp_append(o);
        });
    }
}

impl Decodable for Account {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Self>(buf)?;
        let nonce = l.field::<u64, Self>("Nonce")?;
        let balance = l.field::<U256, Self>("Balance")?;
        let root = l.field::<Vec<u8>, Self>("Root")?;
        let code_hash = l.field::<Vec<u8>, Self>("CodeHash")?;
        l.finish_for::<Self>()?;
        Ok(Account { nonce, balance, root, code_hash })
    }

    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "snapshot.Account".into()
    }
}

/// Go `SlimAccount`: converts a normal Ethereum account into the slim format.
pub fn slim_account(nonce: u64, balance: U256, root: &Hash, codehash: &[u8]) -> Account {
    let mut slim = Account { nonce, balance, root: Vec::new(), code_hash: Vec::new() };
    if *root != EMPTY_ROOT_HASH {
        slim.root = root.0.to_vec();
    }
    if codehash != EMPTY_CODE_HASH.0 {
        slim.code_hash = codehash.to_vec();
    }
    slim
}

/// Go `SlimAccountRLP`: converts a normal Ethereum account into a slim RLP encoded account.
pub fn slim_account_rlp(nonce: u64, balance: U256, root: &Hash, codehash: &[u8]) -> Vec<u8> {
    quorum_rlp::encode(&slim_account(nonce, balance, root, codehash))
}

/// Go `FullAccount`: decodes the data on the 'slim RLP' format and returns the consensus
/// format account.
pub fn full_account(data: &[u8]) -> Result<Account, quorum_rlp::Error> {
    let mut account: Account = quorum_rlp::decode(data)?;
    if account.root.is_empty() {
        account.root = EMPTY_ROOT_HASH.0.to_vec();
    }
    if account.code_hash.is_empty() {
        account.code_hash = EMPTY_CODE_HASH.0.to_vec();
    }
    Ok(account)
}

/// Go `FullAccountRLP`: converts data on the 'slim RLP' format into the full RLP-format.
pub fn full_account_rlp(data: &[u8]) -> Result<Vec<u8>, quorum_rlp::Error> {
    let account = full_account(data)?;
    Ok(quorum_rlp::encode(&account))
}
