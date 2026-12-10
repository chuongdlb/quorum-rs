//! The hooks `core` uses of Go's `permission/core` package (`IsV2Permission`,
//! `CheckAccountPermission`).
//!
//! The permission package is not part of this crate: the node installs the callbacks at start up.
//! While none is installed `is_v2_permission()` is false, exactly like Go before the permission
//! service has been initialised.

use quorum_common::{Address, U256};
use std::sync::{Arc, RwLock};

/// `CheckAccountPermission(from, to, value, data, gas, gasPrice) error`
pub type CheckAccountPermissionFn = dyn Fn(&Address, Option<&Address>, &U256, &[u8], u64, &U256) -> Result<(), String> + Send + Sync;

/// `IsV2Permission() bool`
pub type IsV2PermissionFn = dyn Fn() -> bool + Send + Sync;

static HOOKS: RwLock<Option<(Arc<IsV2PermissionFn>, Arc<CheckAccountPermissionFn>)>> = RwLock::new(None);

/// Installs (or, with `None`, removes) the permission callbacks.
pub fn set_permission_hooks(hooks: Option<(Arc<IsV2PermissionFn>, Arc<CheckAccountPermissionFn>)>) {
    *HOOKS.write().unwrap() = hooks;
}

/// `core.IsV2Permission()`
pub fn is_v2_permission() -> bool {
    match &*HOOKS.read().unwrap() {
        Some((is_v2, _)) => is_v2(),
        None => false,
    }
}

/// `core.CheckAccountPermission(...)`
pub fn check_account_permission(from: &Address, to: Option<&Address>, value: &U256, data: &[u8], gas: u64, gas_price: &U256) -> Result<(), String> {
    match &*HOOKS.read().unwrap() {
        Some((_, check)) => check(from, to, value, data, gas, gas_price),
        None => Ok(()),
    }
}
