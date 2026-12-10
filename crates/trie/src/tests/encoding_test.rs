//! Port of `trie/encoding_test.go`.
use super::gorand::Rand;
use crate::encoding::*;

#[test]
fn test_hex_compact() {
    let tests: Vec<(Vec<u8>, Vec<u8>)> = vec![
        // empty keys, with and without terminator.
        (vec![], vec![0x00]),
        (vec![16], vec![0x20]),
        // odd length, no terminator
        (vec![1, 2, 3, 4, 5], vec![0x11, 0x23, 0x45]),
        // even length, no terminator
        (vec![0, 1, 2, 3, 4, 5], vec![0x00, 0x01, 0x23, 0x45]),
        // odd length, terminator
        (vec![15, 1, 12, 11, 8, 16], vec![0x3f, 0x1c, 0xb8]),
        // even length, terminator
        (vec![0, 15, 1, 12, 11, 8, 16], vec![0x20, 0x0f, 0x1c, 0xb8]),
    ];
    for (hex, compact) in tests {
        assert_eq!(hex_to_compact(&hex), compact, "hexToCompact({:x?})", hex);
        assert_eq!(compact_to_hex(&compact), hex, "compactToHex({:x?})", compact);
    }
}

#[test]
fn test_hex_keybytes() {
    let tests: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = vec![
        (vec![], vec![16], vec![16]),
        (vec![], vec![], vec![16]),
        (vec![0x12, 0x34, 0x56], vec![1, 2, 3, 4, 5, 6, 16], vec![1, 2, 3, 4, 5, 6, 16]),
        (vec![0x12, 0x34, 0x5], vec![1, 2, 3, 4, 0, 5, 16], vec![1, 2, 3, 4, 0, 5, 16]),
        (vec![0x12, 0x34, 0x56], vec![1, 2, 3, 4, 5, 6], vec![1, 2, 3, 4, 5, 6, 16]),
    ];
    for (key, hex_in, hex_out) in tests {
        assert_eq!(keybytes_to_hex(&key), hex_out, "keybytesToHex({:x?})", key);
        assert_eq!(hex_to_keybytes(&hex_in), key, "hexToKeybytes({:x?})", hex_in);
    }
}

#[test]
fn test_hex_to_compact_in_place() {
    for (i, key_s) in [
        "00",
        "060a040c0f000a090b040803010801010900080d090a0a0d0903000b10",
        "10",
    ]
    .iter()
    .enumerate()
    {
        let mut hex_bytes = hex::decode(key_s).unwrap();
        let exp = hex_to_compact(&hex_bytes);
        let sz = hex_to_compact_in_place(&mut hex_bytes);
        assert_eq!(&hex_bytes[..sz], &exp[..], "test {}: encoding err inp {}", i, key_s);
    }
}

#[test]
fn test_hex_to_compact_in_place_random() {
    let mut r = Rand::new(1);
    for _ in 0..10000 {
        let l = r.intn(128);
        let key = r.bytes(l);
        let mut hex_bytes = keybytes_to_hex(&key);
        let hex_orig = hex_bytes.clone();
        let exp = hex_to_compact(&hex_bytes);
        let sz = hex_to_compact_in_place(&mut hex_bytes);
        assert_eq!(&hex_bytes[..sz], &exp[..], "encoding err cpt {:x?} hex {:x?}", key, hex_orig);
    }
}
