//! Port of `accounts/abi/bind/util.go`.

use super::{BindError, DeployBackend, ERR_NO_CODE_AFTER_DEPLOY};
use quorum_common::Address;
use quorum_rpc::Context;
use quorum_types::{Receipt, Transaction};
use std::time::{Duration, Instant};

/// Go `WaitMined`: waits for tx to be mined on the blockchain. It stops waiting when the
/// context is canceled.
pub fn wait_mined(ctx: &Context, b: &dyn DeployBackend, tx: &Transaction) -> Result<Receipt, BindError> {
    wait_mined_every(ctx, b, tx, Duration::from_secs(1))
}

/// `WaitMined` with the query interval (Go hard codes one second).
pub fn wait_mined_every(ctx: &Context, b: &dyn DeployBackend, tx: &Transaction, interval: Duration) -> Result<Receipt, BindError> {
    let hash = tx.hash();
    let mut next = Instant::now() + interval;
    loop {
        match b.transaction_receipt(ctx, &hash) {
            Ok(Some(receipt)) => return Ok(receipt),
            Ok(None) => log::trace!("Transaction not yet mined hash={:?}", hash),
            Err(e) => log::trace!("Receipt retrieval failed hash={:?} err={}", hash, e),
        }
        // select { case <-ctx.Done(): ...; case <-queryTicker.C: }
        loop {
            if let Some(e) = ctx.err() {
                return Err(BindError(e.to_string()));
            }
            let now = Instant::now();
            if now >= next {
                next += interval;
                break;
            }
            std::thread::sleep((next - now).min(Duration::from_millis(5)));
        }
    }
}

/// The error of [`wait_deployed`]. Go returns `(address, err)`, with a non-zero address when
/// the deployment was mined but no code ended up at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeployError {
    pub address: Address,
    pub error: BindError,
}

impl From<BindError> for DeployError {
    fn from(error: BindError) -> Self {
        DeployError { address: Address::default(), error }
    }
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

/// Go `WaitDeployed`: waits for a contract deployment transaction and returns the on-chain
/// contract address when it is mined. It stops waiting when ctx is canceled.
pub fn wait_deployed(ctx: &Context, b: &dyn DeployBackend, tx: &Transaction) -> Result<Address, DeployError> {
    wait_deployed_every(ctx, b, tx, Duration::from_secs(1))
}

pub fn wait_deployed_every(ctx: &Context, b: &dyn DeployBackend, tx: &Transaction, interval: Duration) -> Result<Address, DeployError> {
    if tx.to().is_some() {
        return Err(BindError::new("tx is not contract creation").into());
    }
    let receipt = wait_mined_every(ctx, b, tx, interval)?;
    if receipt.contract_address == Address::default() {
        return Err(BindError::new("zero address").into());
    }
    // Check that code has indeed been deployed at the address. This matters on pre-Homestead
    // chains: OOG in the constructor could leave an empty account behind.
    let address = receipt.contract_address;
    match b.code_at(ctx, &address, None) {
        Ok(c) if c.is_empty() => Err(DeployError { address, error: BindError(ERR_NO_CODE_AFTER_DEPLOY.into()) }),
        Ok(_) => Ok(address),
        Err(error) => Err(DeployError { address, error }),
    }
}
