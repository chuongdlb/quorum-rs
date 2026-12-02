//! Port of `common/slice.go` (Quorum helpers).

use std::collections::HashSet;

/// Go `common.ContainsAll`: true if all elements of at least one of the `targets` are in
/// `source`. With no targets the result is false; an empty target is trivially contained.
pub fn contains_all<S: AsRef<str>, T: AsRef<str>>(source: &[S], targets: &[&[T]]) -> bool {
    let mark: HashSet<&str> = source.iter().map(|s| s.as_ref()).collect();
    targets.iter().any(|t| t.iter().all(|s| mark.contains(s.as_ref())))
}

/// Go `common.AppendSkipDuplicates`: appends the `elems` that are not already in `slice`.
/// Duplicates among `elems` themselves are kept (only the original slice is checked).
pub fn append_skip_duplicates(slice: &[String], elems: &[&str]) -> Vec<String> {
    let mark: HashSet<&str> = slice.iter().map(|s| s.as_str()).collect();
    let mut result = slice.to_vec();
    for e in elems {
        if !mark.contains(e) {
            result.push((*e).to_string());
        }
    }
    result
}
