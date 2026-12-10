//! CRC-32C (Castagnoli), reflected, as `hash/crc32` with `crc32.Castagnoli`:
//! `update(prev, data)` equals Go's `crc32.Update(prev, castagnoliTable, data)`.

const POLY: u32 = 0x82f6_3b78;

const fn make_table() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { (c >> 1) ^ POLY } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut c = t[0][i];
        let mut j = 1;
        while j < 8 {
            c = t[0][(c & 0xff) as usize] ^ (c >> 8);
            t[j][i] = c;
            j += 1;
        }
        i += 1;
    }
    t
}

static TABLE: [[u32; 256]; 8] = make_table();

/// `crc32.Update(crc, table, p)`.
pub fn update(crc: u32, p: &[u8]) -> u32 {
    let mut c = !crc;
    let mut p = p;
    while p.len() >= 8 {
        let lo = u32::from_le_bytes([p[0], p[1], p[2], p[3]]) ^ c;
        let hi = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
        c = TABLE[7][(lo & 0xff) as usize]
            ^ TABLE[6][((lo >> 8) & 0xff) as usize]
            ^ TABLE[5][((lo >> 16) & 0xff) as usize]
            ^ TABLE[4][(lo >> 24) as usize]
            ^ TABLE[3][(hi & 0xff) as usize]
            ^ TABLE[2][((hi >> 8) & 0xff) as usize]
            ^ TABLE[1][((hi >> 16) & 0xff) as usize]
            ^ TABLE[0][(hi >> 24) as usize];
        p = &p[8..];
    }
    for &b in p {
        c = TABLE[0][((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// Running checksum, `pkg/crc`: `New(prev, table)` then `Write` / `Sum32`.
#[derive(Clone, Copy, Debug)]
pub struct Digest {
    crc: u32,
}

impl Digest {
    pub fn new(prev: u32) -> Digest {
        Digest { crc: prev }
    }
    pub fn write(&mut self, p: &[u8]) {
        self.crc = update(self.crc, p);
    }
    pub fn sum32(&self) -> u32 {
        self.crc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // RFC 3720 / well-known CRC-32C check value
        assert_eq!(update(0, b"123456789"), 0xe306_9283);
        assert_eq!(update(0, b""), 0);
        // chaining equals one shot
        let a = update(0, b"hello ");
        assert_eq!(update(a, b"world"), update(0, b"hello world"));
        // long input exercises the 8-byte path
        let v: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut c = 0;
        for ch in v.chunks(13) {
            c = update(c, ch);
        }
        assert_eq!(c, update(0, &v));
        let mut slow = !0u32;
        for &b in &v {
            slow = TABLE[0][((slow ^ b as u32) & 0xff) as usize] ^ (slow >> 8);
        }
        assert_eq!(!slow, c);
    }
}
