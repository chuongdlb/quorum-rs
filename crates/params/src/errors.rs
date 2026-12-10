//! Port of `params/errors.go` plus the ad-hoc `errors.New` values returned by `ChainConfig`.

/// Errors returned by the `ChainConfig` validation helpers. `Display` is the Go message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("transition algorithm is invalid, should be either `ibft` or `qbft`")]
    TransitionAlgorithm,
    #[error("block number not given in transitions data")]
    BlockNumberMissing,
    #[error("block order should be ascending")]
    BlockOrder,
    #[error("can't transition from qbft to ibft")]
    Transition,
    #[error("can't use transition algorithm and testQBFTBlock at the same time")]
    TestQBFTBlockAndTransitions,
    #[error("can't use transition ContractSizeLimit and MaxCodeSizeConfig at the same time")]
    MaxCodeSizeConfigAndTransitions,
    #[error("transition contract code size must be between 24 and 128")]
    ContractSizeLimit,
    #[error("validator selection mode is invalid, should be either `contract` or `blockheader`")]
    ValidatorSelectionMode,
    #[error("validator selection mode is missing, should specify `contract` when using validatorcontractaddress")]
    MissingValidatorSelectionMode,
    #[error("genesis transaction size limit must be between 32 and 128")]
    TransactionSizeLimit,
    #[error("beneficiary mode is not valid")]
    BeneficiaryMode,
    /// `ErrTransitionIncompatible(field)`.
    #[error("transitions.{0} data incompatible. {0} historical data does not match")]
    TransitionIncompatible(String),
    /// Any other `errors.New(...)` / `fmt.Errorf(...)` message from `config.go`.
    #[error("{0}")]
    Msg(String),
}
