//! Port of `eth/downloader/modes.go`.

use std::fmt;

/// Go `SyncMode`: the synchronisation mode of the downloader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct SyncMode(pub u32);

impl SyncMode {
    /// Synchronise the entire blockchain history from full blocks
    pub const FULL_SYNC: SyncMode = SyncMode(0);
    /// Quickly download the headers, full sync only at the chain
    pub const FAST_SYNC: SyncMode = SyncMode(1);
    /// Download the chain and the state via compact snapshots
    pub const SNAP_SYNC: SyncMode = SyncMode(2);
    /// Download only the headers and terminate afterwards
    pub const LIGHT_SYNC: SyncMode = SyncMode(3);
    /// Used by raft: perform a full sync until the requested hash, and no further
    pub const BOUNDED_FULL_SYNC: SyncMode = SyncMode(100);

    /// Go `IsValid`.
    pub fn is_valid(&self) -> bool {
        self.0 <= Self::LIGHT_SYNC.0
    }

    /// Go `MarshalText`.
    pub fn marshal_text(&self) -> Result<&'static str, String> {
        match *self {
            Self::FULL_SYNC => Ok("full"),
            Self::FAST_SYNC => Ok("fast"),
            Self::SNAP_SYNC => Ok("snap"),
            Self::LIGHT_SYNC => Ok("light"),
            _ => Err(format!("unknown sync mode {}", self.0)),
        }
    }

    /// Go `UnmarshalText`.
    pub fn unmarshal_text(text: &str) -> Result<SyncMode, String> {
        match text {
            "full" => Ok(Self::FULL_SYNC),
            "fast" => Ok(Self::FAST_SYNC),
            "snap" => Ok(Self::SNAP_SYNC),
            "light" => Ok(Self::LIGHT_SYNC),
            _ => Err(format!("unknown sync mode {:?}, want \"full\", \"fast\" or \"light\"", text)),
        }
    }
}

impl fmt::Display for SyncMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::FULL_SYNC => "full",
            Self::FAST_SYNC => "fast",
            Self::SNAP_SYNC => "snap",
            Self::LIGHT_SYNC => "light",
            _ => "unknown",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip() {
        for m in [SyncMode::FULL_SYNC, SyncMode::FAST_SYNC, SyncMode::SNAP_SYNC, SyncMode::LIGHT_SYNC] {
            assert_eq!(SyncMode::unmarshal_text(m.marshal_text().unwrap()).unwrap(), m);
            assert!(m.is_valid());
        }
        assert!(!SyncMode::BOUNDED_FULL_SYNC.is_valid());
        assert_eq!(SyncMode::BOUNDED_FULL_SYNC.to_string(), "unknown");
        assert!(SyncMode::BOUNDED_FULL_SYNC.marshal_text().is_err());
        assert_eq!(SyncMode::unmarshal_text("x").unwrap_err(), "unknown sync mode \"x\", want \"full\", \"fast\" or \"light\"");
    }
}
