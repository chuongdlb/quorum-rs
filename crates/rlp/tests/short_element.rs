//! Regression tests for audit finding W-1: a list element whose own list is too short is a
//! malformed element (Go: "too few elements for T"); it must never be read as the end of the
//! enclosing list.

use quorum_rlp::{decode, decode_array, decode_vec, Decodable, Error, ListDecoder, Result};

/// A struct decoder written by hand on `ListDecoder::next`, the pattern used all over the
/// workspace. When its list runs short, `next` reports the bare end-of-list sentinel.
#[derive(Debug, PartialEq)]
struct Pair(u64, u64);

impl Decodable for Pair {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let p = Pair(l.next()?, l.next()?);
        l.finish()?;
        Ok(p)
    }
}

/// `[pairs..., opt]` with a hand-written decoder using the optional-element helper.
#[derive(Debug, PartialEq)]
struct Outer(Pair, Option<Pair>);

impl Decodable for Outer {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let o = Outer(l.next()?, l.next_optional()?);
        l.finish()?;
        Ok(o)
    }
}

const GOOD: &[u8] = &[0xc2, 0x01, 0x02]; // [1, 2]
const SHORT: &[u8] = &[0xc1, 0x03]; // [3]

fn list(items: &[&[u8]]) -> Vec<u8> {
    let body: Vec<u8> = items.concat();
    assert!(body.len() < 56);
    let mut out = vec![0xc0 + body.len() as u8];
    out.extend_from_slice(&body);
    out
}

fn assert_too_few<T: std::fmt::Debug>(r: Result<T>) {
    match r {
        Err(Error::TooFewElements) => panic!("the bare end-of-list sentinel leaked"),
        Err(e) => assert!(e.to_string().contains("too few elements"), "{e}"),
        Ok(v) => panic!("accepted a list with a short element: {v:?}"),
    }
}

#[test]
fn short_last_element_is_rejected() {
    let enc = list(&[GOOD, SHORT]);
    assert_too_few(decode_vec::<Pair>(&mut &enc[..]));
}

#[test]
fn short_first_and_middle_elements_are_rejected() {
    assert_too_few(decode_vec::<Pair>(&mut &list(&[SHORT, GOOD])[..]));
    assert_too_few(decode_vec::<Pair>(&mut &list(&[GOOD, SHORT, GOOD])[..]));
    assert_too_few(decode_vec::<Pair>(&mut &list(&[SHORT])[..]));
}

#[test]
fn empty_inner_list_is_rejected() {
    assert_too_few(decode_vec::<Pair>(&mut &list(&[GOOD, &[0xc0]])[..]));
}

#[test]
fn well_formed_lists_still_decode() {
    assert_eq!(decode_vec::<Pair>(&mut &list(&[])[..]).unwrap(), vec![]);
    assert_eq!(decode_vec::<Pair>(&mut &list(&[GOOD, GOOD])[..]).unwrap(), vec![Pair(1, 2), Pair(1, 2)]);
}

#[test]
fn fixed_arrays_reject_short_elements() {
    assert_too_few(decode_array::<Pair, 2>(&mut &list(&[GOOD, SHORT])[..]));
    assert_eq!(decode_array::<Pair, 2>(&mut &list(&[GOOD, GOOD])[..]).unwrap(), [Pair(1, 2), Pair(1, 2)]);
    // too few elements in the array itself stays Go's array error
    let e = decode_array::<Pair, 2>(&mut &list(&[GOOD])[..]).unwrap_err();
    assert!(e.to_string().contains("input list has too few elements"), "{e}");
}

#[test]
fn nested_and_optional_elements_reject_short_elements() {
    // required element short
    assert_too_few(decode::<Outer>(&list(&[SHORT])));
    // optional element present but short: malformed, not "absent"
    assert_too_few(decode::<Outer>(&list(&[GOOD, SHORT])));
    // optional element absent
    assert_eq!(decode::<Outer>(&list(&[GOOD])).unwrap(), Outer(Pair(1, 2), None));
    assert_eq!(decode::<Outer>(&list(&[GOOD, GOOD])).unwrap(), Outer(Pair(1, 2), Some(Pair(1, 2))));
    // list of outers whose last one has a short inner pair
    let o_good = list(&[GOOD]);
    let o_bad = list(&[SHORT]);
    assert_too_few(decode_vec::<Outer>(&mut &list(&[&o_good, &o_bad])[..]));
}

/// The outer list running out is still reported with the sentinel by `next` itself, which
/// hand-written decoders rely on for trailing optional fields.
#[test]
fn exhausted_list_still_reports_the_sentinel() {
    let enc = list(&[GOOD]);
    let mut l = ListDecoder::new(&mut &enc[..]).unwrap();
    assert_eq!(l.next::<Pair>().unwrap(), Pair(1, 2));
    assert_eq!(l.next::<Pair>(), Err(Error::TooFewElements));
}
