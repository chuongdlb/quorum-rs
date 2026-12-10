//! Port of `core/config.go`.

/// QuorumChainConfig is the configuration of Quorum blockchain
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuorumChainConfig {
    /// if we should save the revert reasons in the Tx Receipts
    revert_reason_enabled: bool,
    /// if this blockchain supports multitenancy
    multi_tenant_enabled: bool,
    /// if the privacy marker is activated
    privacy_marker_enabled: bool,
    /// if the private trie cache is enabled
    private_trie_cache_enabled: bool,
}

impl QuorumChainConfig {
    /// `NewQuorumChainConfig`
    pub fn new(multi_tenant_enabled: bool, revert_reason_enabled: bool, privacy_marker_enabled: bool, private_trie_cache_enabled: bool) -> QuorumChainConfig {
        QuorumChainConfig { multi_tenant_enabled, revert_reason_enabled, privacy_marker_enabled, private_trie_cache_enabled }
    }

    /// RevertReasonEnabled returns true is revert reason feature is enabled
    pub fn revert_reason_enabled(&self) -> bool {
        self.revert_reason_enabled
    }

    /// MultiTenantEnabled returns true is multi-tenancy is enabled
    pub fn multi_tenant_enabled(&self) -> bool {
        self.multi_tenant_enabled
    }

    /// PrivacyMarkerEnabled returns true is privacy marker is enabled
    pub fn privacy_marker_enabled(&self) -> bool {
        self.privacy_marker_enabled
    }

    /// PrivateTrieCacheEnabled returns true if the private cache is enabled
    pub fn private_trie_cache_enabled(&self) -> bool {
        self.private_trie_cache_enabled
    }
}
