//! Port of `core/error.go` (error strings identical to Go).

use quorum_vm::errors::VmError;
use std::fmt;

/// The errors of package `core`. `Wrapped` is Go's `fmt.Errorf("%w: ...", sentinel, ...)`.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// ErrKnownBlock is returned when a block to import is already known locally.
    KnownBlock,
    /// ErrBlacklistedHash is returned if a block to import is on the blacklist.
    BlacklistedHash,
    /// ErrNoGenesis is returned when there is no Genesis Block.
    NoGenesis,
    /// ErrNonceTooLow is returned if the nonce of a transaction is lower than the one present in the local chain.
    NonceTooLow,
    /// ErrNonceTooHigh is returned if the nonce of a transaction is higher than the next one expected.
    NonceTooHigh,
    /// ErrGasLimitReached is returned by the gas pool if the amount of gas required by a transaction is higher than what's left in the block.
    GasLimitReached,
    /// ErrInsufficientFundsForTransfer
    InsufficientFundsForTransfer,
    /// ErrInsufficientFunds
    InsufficientFunds,
    /// ErrGasUintOverflow is returned when calculating gas usage.
    GasUintOverflow,
    /// ErrIntrinsicGas
    IntrinsicGas,
    /// ErrTxTypeNotSupported
    TxTypeNotSupported,
    // Quorum
    AbortBlocksProcessing,
    ContractManagedPartiesCheckFailed,
    PrivacyMetadataInvalidMerkleRoot,
    PrivacyEnhancedReceivedWhenDisabled,
    PrivateContractInteractionVerificationFailed,
    /// `multitenancy.ErrNotAuthorized`
    NotAuthorized,
    /// A consensus engine error (`consensus.ErrUnknownAncestor`, ...)
    Consensus(quorum_consensus::Error),
    /// A VM error returned as a consensus error (e.g. `vm.ErrInsufficientBalance`).
    Vm(VmError),
    /// `fmt.Errorf("%w: <detail>", base)`
    Wrapped(Box<Error>, String),
    /// `fmt.Errorf("<prefix>: %w", inner)`
    Prefixed(String, Box<Error>),
    /// `ErrInvalidGasPrice`: gas price is not enabled for this chain (Quorum)
    InvalidGasPrice,
    /// Any other error text.
    Other(String),
}

impl Error {
    pub fn prefixed(prefix: impl Into<String>, inner: Error) -> Error {
        Error::Prefixed(prefix.into(), Box::new(inner))
    }

    pub fn wrap(base: Error, detail: impl Into<String>) -> Error {
        Error::Wrapped(Box::new(base), detail.into())
    }

    /// Go `errors.Is(self, target)` for the sentinel errors.
    pub fn is(&self, target: &Error) -> bool {
        if self == target {
            return true;
        }
        match self {
            Error::Wrapped(b, _) => b.is(target),
            Error::Prefixed(_, b) => b.is(target),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::KnownBlock => f.write_str("block already known"),
            Error::BlacklistedHash => f.write_str("blacklisted hash"),
            Error::NoGenesis => f.write_str("genesis not found in chain"),
            Error::NonceTooLow => f.write_str("nonce too low"),
            Error::NonceTooHigh => f.write_str("nonce too high"),
            Error::GasLimitReached => f.write_str("gas limit reached"),
            Error::InsufficientFundsForTransfer => f.write_str("insufficient funds for transfer"),
            Error::InsufficientFunds => f.write_str("insufficient funds for gas * price + value"),
            Error::GasUintOverflow => f.write_str("gas uint64 overflow"),
            Error::IntrinsicGas => f.write_str("intrinsic gas too low"),
            Error::TxTypeNotSupported => f.write_str("transaction type not supported"),
            Error::AbortBlocksProcessing => f.write_str("abort during blocks processing"),
            Error::ContractManagedPartiesCheckFailed => f.write_str("managed parties check has failed for contract"),
            // (sic) Go uses the same text for ErrPrivacyEnhancedReceivedWhenDisabled
            Error::PrivacyMetadataInvalidMerkleRoot | Error::PrivacyEnhancedReceivedWhenDisabled => {
                f.write_str("privacy metadata has empty MR for stateValidation flag")
            }
            Error::PrivateContractInteractionVerificationFailed => {
                f.write_str("verification of contract interaction differs from the one returned by Tessera")
            }
            Error::NotAuthorized => f.write_str("not authorized"),
            Error::Consensus(e) => write!(f, "{}", e),
            Error::Vm(e) => write!(f, "{}", e),
            Error::Wrapped(b, d) => write!(f, "{}: {}", b, d),
            Error::Prefixed(p, b) => write!(f, "{}: {}", p, b),
            Error::InvalidGasPrice => f.write_str("Gas price not 0"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<quorum_consensus::Error> for Error {
    fn from(e: quorum_consensus::Error) -> Error {
        Error::Consensus(e)
    }
}

impl From<VmError> for Error {
    fn from(e: VmError) -> Error {
        Error::Vm(e)
    }
}
