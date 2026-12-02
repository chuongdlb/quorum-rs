//! Port of `params/version.go`.

pub const VERSION_MAJOR: u32 = 1; // Major version component of the current release
pub const VERSION_MINOR: u32 = 10; // Minor version component of the current release
pub const VERSION_PATCH: u32 = 3; // Patch version component of the current release
pub const VERSION_META: &str = "stable"; // Version metadata to append to the version string

pub const QUORUM_VERSION_MAJOR: u32 = 24;
pub const QUORUM_VERSION_MINOR: u32 = 4;
pub const QUORUM_VERSION_PATCH: u32 = 1;

/// Go `params.Version`: "1.10.3".
pub const VERSION: &str = "1.10.3";
/// Go `params.VersionWithMeta`: "1.10.3-stable".
pub const VERSION_WITH_META: &str = "1.10.3-stable";
/// Go `params.QuorumVersion`: "24.4.1".
pub const QUORUM_VERSION: &str = "24.4.1";

/// Go `ArchiveVersion`: the version string used in archive filenames.
pub fn archive_version(git_commit: &str) -> String {
    let mut vsn = VERSION.to_string();
    if VERSION_META != "stable" {
        vsn.push('-');
        vsn.push_str(VERSION_META);
    }
    if git_commit.len() >= 8 {
        vsn.push('-');
        vsn.push_str(&git_commit[..8]);
    }
    vsn
}

/// Go `VersionWithCommit`.
pub fn version_with_commit(git_commit: &str, git_date: &str) -> String {
    let mut vsn = VERSION_WITH_META.to_string();
    if git_commit.len() >= 8 {
        vsn.push('-');
        vsn.push_str(&git_commit[..8]);
    }
    if VERSION_META != "stable" && !git_date.is_empty() {
        vsn.push('-');
        vsn.push_str(git_date);
    }
    vsn.push_str("(quorum-v");
    vsn.push_str(QUORUM_VERSION);
    vsn.push(')');
    vsn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_strings() {
        assert_eq!(VERSION, format!("{VERSION_MAJOR}.{VERSION_MINOR}.{VERSION_PATCH}"));
        assert_eq!(QUORUM_VERSION, format!("{QUORUM_VERSION_MAJOR}.{QUORUM_VERSION_MINOR}.{QUORUM_VERSION_PATCH}"));
        assert_eq!(VERSION_WITH_META, format!("{VERSION}-{VERSION_META}"));
        assert_eq!(version_with_commit("0123456789", "20240101"), "1.10.3-stable-01234567(quorum-v24.4.1)");
        assert_eq!(version_with_commit("abc", ""), "1.10.3-stable(quorum-v24.4.1)");
        assert_eq!(archive_version("0123456789"), "1.10.3-01234567");
    }
}
