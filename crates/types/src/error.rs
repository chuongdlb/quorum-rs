//! Errors of `core/types`. `Display` text is identical to the Go error strings.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid transaction v, r, s values")]
    InvalidSig,
    #[error("transaction type does not supported EIP-155 protected signatures")]
    UnexpectedProtection,
    #[error("transaction type not valid in this context")]
    InvalidTxType,
    #[error("transaction type not supported")]
    TxTypeNotSupported,
    #[error("empty typed transaction bytes")]
    EmptyTypedTx,
    #[error("invalid chain id for signer")]
    InvalidChainId,
    #[error("invalid public key")]
    InvalidPublicKey,
    #[error("invalid istanbul header extra-data")]
    InvalidIstanbulHeaderExtra,
    #[error("{0}")]
    Rlp(#[from] quorum_rlp::Error),
    #[error("{0}")]
    Crypto(String),
    /// Any other Go `errors.New`/`fmt.Errorf` message (JSON decoding, receipts, istanbul, ...).
    #[error("{0}")]
    Msg(String),
}

impl From<quorum_crypto::Error> for Error {
    fn from(e: quorum_crypto::Error) -> Self {
        Error::Crypto(e.to_string())
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Msg(s)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
