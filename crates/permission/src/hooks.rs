//! The functions the rest of the node calls into the permission package with (Go's package level
//! functions of `permission/core`): installed once, at start up, by `bin/geth`.

use std::sync::Arc;

use quorum_core::permission::set_permission_hooks;

use crate::core::PermissionCore;

/// Installs `core.IsV2Permission` and `core.CheckAccountPermission` for the `core` crate (the
/// transaction pool and the state processor call them).
///
/// The `core` hook hands over the payload as a slice, so the transaction type is decided as for a
/// transaction decoded from the wire in Go (`data != nil`): a call with an empty payload is a
/// contract call, not a value transfer. The two are treated alike by both models (V1 allows both
/// for `Transact`; the V2 contract is not told the type).
pub fn install_core_hooks(core: &Arc<PermissionCore>) {
    let c1 = core.clone();
    let c2 = core.clone();
    set_permission_hooks(Some((
        Arc::new(move || c1.is_v2_permission()),
        Arc::new(move |from, to, value, data, gas, gas_price| c2.check_account_permission(from, to, value, Some(data), gas, gas_price)),
    )));
}

/// Removes the hooks (tests).
pub fn remove_core_hooks() {
    set_permission_hooks(None);
}
