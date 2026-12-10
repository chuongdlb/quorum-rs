//! Go `state.Account`: the consensus representation of accounts stored in the account trie.

use quorum_common::{Hash, U256, EMPTY_CODE_HASH};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    /// merkle root of the storage trie
    pub root: Hash,
    pub code_hash: Vec<u8>,
}

impl Default for Account {
    fn default() -> Self {
        Account { nonce: 0, balance: U256::ZERO, root: Hash::ZERO, code_hash: Vec::new() }
    }
}

impl Account {
    /// The defaults `newObject` fills in.
    pub(crate) fn with_defaults(mut self) -> Account {
        if self.code_hash.is_empty() {
            self.code_hash = EMPTY_CODE_HASH.0.to_vec();
        }
        if self.root == Hash::ZERO {
            self.root = crate::EMPTY_ROOT;
        }
        self
    }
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
        let mut l = ListDecoder::new(buf)?;
        let nonce = l.next::<u64>()?;
        let balance = l.next::<U256>()?;
        let root = l.next::<Hash>()?;
        let code_hash = l.next::<Vec<u8>>()?;
        l.finish()?;
        Ok(Account { nonce, balance, root, code_hash })
    }
}
