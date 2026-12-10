//! Port of `p2p/dnsdisc/sync_test.go`.

use super::sync::LinkCache;

#[test]
fn link_cache() {
    let mut lc = LinkCache::default();

    // Check adding links.
    lc.add_link("1", "2");
    assert!(lc.changed, "changed flag not set");
    lc.changed = false;
    lc.add_link("1", "2");
    assert!(!lc.changed, "changed flag set after adding link that's already present");
    lc.add_link("2", "3");
    lc.add_link("3", "1");
    lc.add_link("2", "4");
    lc.changed = false;

    assert!(lc.is_referenced("3"), "3 not referenced");
    assert!(!lc.is_referenced("6"), "6 is referenced");

    lc.reset_links("1", None);
    assert!(lc.changed, "changed flag not set");
    assert!(lc.backrefs.is_empty(), "reference maps should be empty: {lc:?}");
}

#[test]
fn link_cache_random() {
    let tags: Vec<String> = (0..1000).map(|i| i.to_string()).collect();

    // Create random links.
    let mut lc = LinkCache::default();
    let mut remove = vec![];
    for _ in 0..100 {
        let a = &tags[super::sync::rand_intn(tags.len())];
        let b = &tags[super::sync::rand_intn(tags.len())];
        lc.add_link(a, b);
        remove.push(a.clone());
    }

    // Remove all the links.
    for s in &remove {
        lc.reset_links(s, None);
    }
    assert!(lc.backrefs.is_empty(), "reference maps should be empty: {lc:?}");
}
