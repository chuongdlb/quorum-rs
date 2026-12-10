//! Port of `trie/encoding.go`.
//!
//! Trie keys are dealt with in three distinct encodings:
//!
//! KEYBYTES encoding contains the actual key and nothing else. This encoding is the
//! input to most API functions.
//!
//! HEX encoding contains one byte for each nibble of the key and an optional trailing
//! 'terminator' byte of value 0x10 which indicates whether or not the node at the key
//! contains a value. Hex key encoding is used for nodes loaded in memory because it's
//! convenient to access.
//!
//! COMPACT encoding is defined by the Ethereum Yellow Paper (it's called "hex prefix
//! encoding" there) and contains the bytes of the key and a flag. The high nibble of the
//! first byte contains the flag; the lowest bit encoding the oddness of the length and
//! the second-lowest encoding whether the node at the key is a value node. The low nibble
//! of the first byte is zero in the case of an even number of nibbles and the first nibble
//! in the case of an odd number. All remaining nibbles (now an even number) fit properly
//! into the remaining bytes. Compact encoding is used for nodes stored on disk.

/// Go `hexToCompact`.
pub fn hex_to_compact(hex: &[u8]) -> Vec<u8> {
    let mut terminator = 0u8;
    let mut hex = hex;
    if has_term(hex) {
        terminator = 1;
        hex = &hex[..hex.len() - 1];
    }
    let mut buf = vec![0u8; hex.len() / 2 + 1];
    buf[0] = terminator << 5; // the flag byte
    if hex.len() & 1 == 1 {
        buf[0] |= 1 << 4; // odd flag
        buf[0] |= hex[0]; // first nibble is contained in the first byte
        hex = &hex[1..];
    }
    decode_nibbles(hex, &mut buf[1..]);
    buf
}

/// Appends the compact encoding of `hex` to `out` (allocation free `hex_to_compact`).
pub(crate) fn hex_to_compact_into(hex: &[u8], out: &mut Vec<u8>) {
    let mut terminator = 0u8;
    let mut hex = hex;
    if has_term(hex) {
        terminator = 1;
        hex = &hex[..hex.len() - 1];
    }
    let mut first = terminator << 5;
    if hex.len() & 1 == 1 {
        first |= 1 << 4;
        first |= hex[0];
        hex = &hex[1..];
    }
    out.push(first);
    let mut i = 0;
    while i < hex.len() {
        out.push(hex[i] << 4 | hex[i + 1]);
        i += 2;
    }
}

/// Go `hexToCompactInPlace`: places the compact key in the input buffer, returning the
/// length needed for the representation.
pub fn hex_to_compact_in_place(hex: &mut [u8]) -> usize {
    let mut hex_len = hex.len(); // length of the hex input
    let mut first_byte = 0u8;
    // Check if we have a terminator there
    if hex_len > 0 && hex[hex_len - 1] == 16 {
        first_byte = 1 << 5;
        hex_len -= 1; // last part was the terminator, ignore that
    }
    let bin_len = hex_len / 2 + 1;
    let mut ni = 0; // index in hex
    let mut bi = 1; // index in bin (compact)
    if hex_len & 1 == 1 {
        first_byte |= 1 << 4; // odd flag
        first_byte |= hex[0]; // first nibble is contained in the first byte
        ni += 1;
    }
    while ni < hex_len {
        hex[bi] = hex[ni] << 4 | hex[ni + 1];
        bi += 1;
        ni += 2;
    }
    hex[0] = first_byte;
    bin_len
}

/// Go `compactToHex`.
pub fn compact_to_hex(compact: &[u8]) -> Vec<u8> {
    if compact.is_empty() {
        return Vec::new();
    }
    let mut base = keybytes_to_hex(compact);
    // delete terminator flag
    if base[0] < 2 {
        base.truncate(base.len() - 1);
    }
    // apply odd flag
    let chop = (2 - (base[0] & 1)) as usize;
    base.drain(..chop);
    base
}

/// Go `keybytesToHex`.
pub fn keybytes_to_hex(s: &[u8]) -> Vec<u8> {
    let l = s.len() * 2 + 1;
    let mut nibbles = vec![0u8; l];
    for (i, b) in s.iter().enumerate() {
        nibbles[i * 2] = b / 16;
        nibbles[i * 2 + 1] = b % 16;
    }
    nibbles[l - 1] = 16;
    nibbles
}

/// Go `hexToKeybytes`: turns hex nibbles into key bytes. This can only be used for
/// keys of even length (panics otherwise, as Go does).
pub fn hex_to_keybytes(hex: &[u8]) -> Vec<u8> {
    let mut hex = hex;
    if has_term(hex) {
        hex = &hex[..hex.len() - 1];
    }
    if hex.len() & 1 != 0 {
        panic!("can't convert hex key of odd length");
    }
    let mut key = vec![0u8; hex.len() / 2];
    decode_nibbles(hex, &mut key);
    key
}

/// Go `decodeNibbles`.
pub fn decode_nibbles(nibbles: &[u8], bytes: &mut [u8]) {
    let mut bi = 0;
    let mut ni = 0;
    while ni < nibbles.len() {
        bytes[bi] = nibbles[ni] << 4 | nibbles[ni + 1];
        bi += 1;
        ni += 2;
    }
}

/// Go `prefixLen`: the length of the common prefix of a and b.
pub fn prefix_len(a: &[u8], b: &[u8]) -> usize {
    let length = a.len().min(b.len());
    let mut i = 0;
    while i < length {
        if a[i] != b[i] {
            break;
        }
        i += 1;
    }
    i
}

/// Go `hasTerm`: whether a hex key has the terminator flag.
pub fn has_term(s: &[u8]) -> bool {
    !s.is_empty() && s[s.len() - 1] == 16
}
