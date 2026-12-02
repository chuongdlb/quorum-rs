//! The part of GoQuorum's `plugin` package the node depends on: the settings carried by the
//! node config and the plugin manager hook. The plugin system itself (process launching,
//! gRPC connectors, downloads, verification) is not ported; see the hand-back Gaps.

use crate::errors::Error;
use quorum_rpc::security::AuthenticationManager;
use quorum_rpc::stack::TlsConfigurationSource;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Go `plugin.SecurityPluginInterfaceName` and friends.
pub const HELLO_WORLD_PLUGIN_INTERFACE_NAME: &str = "helloworld";
pub const SECURITY_PLUGIN_INTERFACE_NAME: &str = "security";
pub const ACCOUNT_PLUGIN_INTERFACE_NAME: &str = "account";
pub const QLIGHT_TOKEN_MANAGER_PLUGIN_INTERFACE_NAME: &str = "qlighttokenmanager";

/// Go `plugin.PluginDefinition`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginDefinition {
    pub name: String,
    pub version: String,
    /// Plugin configuration in the form of a map/slice/string (JSON value).
    pub config: Option<serde_json::Value>,
}

/// Go `plugin.PluginCentralConfiguration`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginCentralConfiguration {
    pub cert_fingerprint: String,
    pub base_url: String,
    pub public_key_uri: String,
    pub insecure_skip_tls_verify: bool,
    pub plugin_dist_path_template: String,
    pub plugin_sig_path_template: String,
}

/// Go `plugin.Settings`: defines the plugins used in the node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Go `EnvironmentAwaredValue`: `env://NAME` references are resolved by the plugin
    /// package; the node only joins and absolutises the path.
    pub base_dir: String,
    pub central_config: Option<PluginCentralConfiguration>,
    pub providers: BTreeMap<String, PluginDefinition>,
}

/// Go `*plugin.PluginManager` as seen by the node.
pub trait PluginManager: Send + Sync {
    /// Go `Start`.
    fn start(&self) -> Result<(), Error>;
    /// Go `Stop`.
    fn stop(&self) -> Result<(), Error>;
    /// Go `IsEnabled`.
    fn is_enabled(&self, name: &str) -> bool;
    /// Go `PluginsInfo`: serialised under `plugins` in `admin_nodeInfo`.
    fn plugins_info(&self) -> serde_json::Value;
    /// The TLS configuration source and authentication manager of the security plugin.
    fn security_supports(&self) -> Result<(Option<Arc<dyn TlsConfigurationSource>>, Option<Arc<dyn AuthenticationManager>>), Error>;
}

/// Go `plugin.NewEmptyPluginManager`: used when plugins are not enabled.
#[derive(Default)]
pub struct EmptyPluginManager;

impl PluginManager for EmptyPluginManager {
    fn start(&self) -> Result<(), Error> {
        Ok(())
    }
    fn stop(&self) -> Result<(), Error> {
        Ok(())
    }
    fn is_enabled(&self, _name: &str) -> bool {
        false
    }
    fn plugins_info(&self) -> serde_json::Value {
        // Go: an `EmptyPluginManager.PluginsInfo()` returns an empty (non-nil) map
        serde_json::json!({})
    }
    fn security_supports(&self) -> Result<(Option<Arc<dyn TlsConfigurationSource>>, Option<Arc<dyn AuthenticationManager>>), Error> {
        Ok((None, None))
    }
}
