//! Port of `trie/database_test.go`.
use super::mem_db;
use quorum_common::Hash;

/// Tests that the trie database returns a missing trie node error if attempting to retrieve the
/// meta root.
#[test]
fn test_database_metaroot_fetch() {
    let db = mem_db();
    assert!(db.node(&Hash::ZERO).is_err(), "metaroot retrieval succeeded");
}
