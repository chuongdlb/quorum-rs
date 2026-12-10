//! Port of `params/network_params.go`.

pub const BLOOM_BITS_BLOCKS: u64 = 4096;
pub const BLOOM_BITS_BLOCKS_CLIENT: u64 = 32768;
pub const BLOOM_CONFIRMS: u64 = 256;
pub const CHT_FREQUENCY: u64 = 32768;
pub const BLOOM_TRIE_FREQUENCY: u64 = 32768;
pub const HELPER_TRIE_CONFIRMATIONS: u64 = 2048;
pub const HELPER_TRIE_PROCESS_CONFIRMATIONS: u64 = 256;
pub const CHECKPOINT_FREQUENCY: u64 = 32768;
pub const CHECKPOINT_PROCESS_CONFIRMATIONS: u64 = 256;
pub const FULL_IMMUTABILITY_THRESHOLD: u64 = 90000;
pub const LIGHT_IMMUTABILITY_THRESHOLD: u64 = 30000;

static QUORUM_IMMUTABILITY_THRESHOLD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Go `GetImmutabilityThreshold` (returned as `u64`; Go uses `int`).
pub fn get_immutability_threshold() -> u64 {
    get_immutability_threshold_with_default(FULL_IMMUTABILITY_THRESHOLD)
}

/// Go `GetImmutabilityThresholdWithDefault`.
pub fn get_immutability_threshold_with_default(default_value: u64) -> u64 {
    let v = QUORUM_IMMUTABILITY_THRESHOLD.load(std::sync::atomic::Ordering::Relaxed);
    if v > 0 {
        v as u64
    } else {
        default_value
    }
}

/// Go `SetQuorumImmutabilityThreshold`.
pub fn set_quorum_immutability_threshold(immutability_threshold: i64) {
    QUORUM_IMMUTABILITY_THRESHOLD.store(immutability_threshold, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quorum_immutability_threshold_params() {
        assert_eq!(get_immutability_threshold(), 90000);
        set_quorum_immutability_threshold(20000);
        assert_eq!(get_immutability_threshold(), 20000);
        assert_eq!(get_immutability_threshold_with_default(5), 20000);
        set_quorum_immutability_threshold(0);
        assert_eq!(get_immutability_threshold_with_default(5), 5);
    }
}
