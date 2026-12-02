//! Port of `github.com/holiman/bloomfilter/v2` (v2.0.3), the bloom filter library used by the
//! snapshot diff layers and by the state pruner.
//!
//! The hashing (rotation by 17 bits and xor with a per-round key), the bit layout and the
//! binary / gzip file format are identical to the Go library, so a filter written by Go is
//! readable here and the other way around. (The 64 bit "mini hash" fed into the filter is
//! computed by the callers.)

use std::io::{self, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha384};

const ROTATION: u32 = 17;
/// Go `MMin`: the minimum Bloom filter bits count.
pub const M_MIN: u64 = 2;
/// Go `KMin`: the minimum number of keys.
pub const K_MIN: u64 = 1;

/// Magic of the binary format: 8 zero bytes and the version string `"v02\n"`.
const HEADER_MAGIC: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, b'v', b'0', b'2', b'\n'];

/// Go `Filter`.
#[derive(Clone)]
pub struct Filter {
    bits: Vec<u64>,
    keys: Vec<u64>,
    /// number of bits the "bits" field should recognize
    m: u64,
    /// number of inserted elements
    n: u64,
}

fn new_bits(m: u64) -> Result<Vec<u64>, String> {
    if m < M_MIN {
        return Err(format!("number of bits in the filter must be >= {} (was {})", M_MIN, m));
    }
    Ok(vec![0u64; ((m + 63) / 64) as usize])
}

fn new_keys_copy(orig: &[u64]) -> Result<Vec<u64>, String> {
    if (orig.len() as u64) < K_MIN {
        return Err(format!("keys must have length {} or greater (was {})", K_MIN, orig.len()));
    }
    for j in 0..orig.len().saturating_sub(1) {
        for i in j + 1..orig.len() {
            if orig[i] == orig[j] {
                return Err("Bloom filter keys must be unique".into());
            }
        }
    }
    Ok(orig.to_vec())
}

fn rand_keys(k: u64) -> Vec<u64> {
    let mut keys = vec![0u64; k as usize];
    // The keys have to be unique (and unpredictable); redraw on the (2^-64) collision.
    loop {
        let mut buf = vec![0u8; keys.len() * 8];
        getrandom::fill(&mut buf).expect("cannot read from the system random source");
        for (i, c) in buf.chunks_exact(8).enumerate() {
            keys[i] = u64::from_le_bytes(c.try_into().unwrap());
        }
        if new_keys_copy(&keys).is_ok() {
            return keys;
        }
    }
}

impl Filter {
    /// Go `New`: creates a new Bloom filter with _m_ bits and _k_ randomly chosen keys.
    pub fn new(m: u64, k: u64) -> Result<Filter, String> {
        Filter::new_with_keys(m, &rand_keys(k))
    }

    /// Go `NewWithKeys`: creates a new Bloom filter with _m_ bits and the given keys.
    pub fn new_with_keys(m: u64, keys: &[u64]) -> Result<Filter, String> {
        let bits = new_bits(m)?;
        let keys = new_keys_copy(keys)?;
        Ok(Filter { bits, keys, m, n: 0 })
    }

    /// Go `NewOptimal`: creates a filter for _maxN_ elements with false positive rate _p_.
    pub fn new_optimal(max_n: u64, p: f64) -> Result<Filter, String> {
        let m = optimal_m(max_n, p);
        let k = optimal_k(m, max_n);
        Filter::new(m, k)
    }

    /// Go `NewCompatible`: a new empty filter with the same size and keys.
    pub fn new_compatible(&self) -> Result<Filter, String> {
        Filter::new_with_keys(self.m, &self.keys)
    }

    /// Go `M`: the number of bits.
    pub fn m(&self) -> u64 {
        self.m
    }

    /// Go `K`: the number of keys.
    pub fn k(&self) -> u64 {
        self.keys.len() as u64
    }

    /// Go `N`: the number of inserted elements.
    pub fn n(&self) -> u64 {
        self.n
    }

    /// Go `AddHash`: adds an already hashed value.
    pub fn add_hash(&mut self, mut hash: u64) {
        for key in &self.keys {
            hash = ((hash << ROTATION) | (hash >> (64 - ROTATION))) ^ key;
            let i = hash % self.m;
            self.bits[(i >> 6) as usize] |= 1u64 << (i & 0x3f);
        }
        self.n += 1;
    }

    /// Go `ContainsHash`: whether the hashed value is (probably) in the filter.
    pub fn contains_hash(&self, mut hash: u64) -> bool {
        let mut r = 1u64;
        for key in &self.keys {
            if r == 0 {
                break;
            }
            hash = ((hash << ROTATION) | (hash >> (64 - ROTATION))) ^ key;
            let i = hash % self.m;
            r &= (self.bits[(i >> 6) as usize] >> (i & 0x3f)) & 1;
        }
        r != 0
    }

    /// Go `Copy`: an independent copy (same keys, bits and count).
    pub fn copy(&self) -> Filter {
        self.clone()
    }

    /// Go `IsCompatible`.
    pub fn is_compatible(&self, other: &Filter) -> bool {
        self.m == other.m && self.keys == other.keys
    }

    /// Go `UnionInPlace`.
    pub fn union_in_place(&mut self, other: &Filter) -> Result<(), String> {
        if !self.is_compatible(other) {
            return Err("incompatible bloom filters".into());
        }
        for (a, b) in self.bits.iter_mut().zip(&other.bits) {
            *a |= *b;
        }
        self.n += other.n;
        Ok(())
    }

    /// Go `MarshallToWriter`: the binary format (magic, k/n/m, keys, bits, SHA-384 trailer).
    /// Returns the number of bytes written and the SHA-384 of the content.
    pub fn marshal_to_writer<W: Write>(&self, out: &mut W) -> io::Result<(usize, [u8; 48])> {
        let mut hasher = Sha384::new();
        let mut count = 0usize;
        let mut put = |out: &mut W, b: &[u8]| -> io::Result<()> {
            out.write_all(b)?;
            hasher.update(b);
            count += b.len();
            Ok(())
        };
        put(out, &HEADER_MAGIC)?;
        for v in [self.k(), self.n, self.m] {
            put(out, &v.to_le_bytes())?;
        }
        let mut kbuf = Vec::with_capacity(self.keys.len() * 8);
        for k in &self.keys {
            kbuf.extend_from_slice(&k.to_le_bytes());
        }
        put(out, &kbuf)?;
        let mut chunk = self.bits.len() / 20;
        if chunk < 512 {
            chunk = 512; // Min 4K bytes (512 uint64s)
        }
        let mut buf = vec![0u8; chunk * 8];
        let mut start = 0;
        while start < self.bits.len() {
            let end = (start + chunk).min(self.bits.len());
            for (i, x) in self.bits[start..end].iter().enumerate() {
                buf[8 * i..8 * i + 8].copy_from_slice(&x.to_le_bytes());
            }
            put(out, &buf[..(end - start) * 8])?;
            start = end;
        }
        let hash: [u8; 48] = hasher.finalize().into();
        out.write_all(&hash)?;
        Ok((count + hash.len(), hash))
    }

    /// Go `MarshalBinary`.
    pub fn marshal_binary(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.marshal_to_writer(&mut v).expect("writing to a vector cannot fail");
        v
    }

    /// Go `UnmarshalFromReader` (as a constructor): reads the binary format.
    pub fn unmarshal_from_reader<R: Read>(input: &mut R) -> Result<Filter, String> {
        struct Hr<'a, R: Read> {
            r: &'a mut R,
            h: Sha384,
        }
        impl<R: Read> Hr<'_, R> {
            fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), String> {
                self.r.read_exact(buf).map_err(|e| {
                    if e.kind() == io::ErrorKind::UnexpectedEof {
                        "unexpected EOF".to_string()
                    } else {
                        e.to_string()
                    }
                })?;
                self.h.update(&*buf);
                Ok(())
            }
        }
        let mut hr = Hr { r: input, h: Sha384::new() };
        let mut magic = [0u8; 12];
        hr.read_exact(&mut magic).map_err(|e| if e == "unexpected EOF" { "EOF".to_string() } else { e })?;
        if magic != HEADER_MAGIC {
            return Err(format!("incompatible version (wrong magic), got {}", magic.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        }
        let mut knm = [0u8; 24];
        hr.read_exact(&mut knm)?;
        let k = u64::from_le_bytes(knm[0..8].try_into().unwrap());
        let n = u64::from_le_bytes(knm[8..16].try_into().unwrap());
        let m = u64::from_le_bytes(knm[16..24].try_into().unwrap());
        if k < K_MIN {
            return Err(format!("keys must have length {} or greater (was {})", K_MIN, k));
        }
        if m < M_MIN {
            return Err(format!("number of bits in the filter must be >= {} (was {})", M_MIN, m));
        }
        // Keys are read before the (potentially huge) bit array is allocated.
        let mut keys = Vec::new();
        for _ in 0..k {
            let mut b = [0u8; 8];
            hr.read_exact(&mut b)?;
            keys.push(u64::from_le_bytes(b));
        }
        let mut bits = new_bits(m)?;
        let mut b = [0u8; 8];
        for w in bits.iter_mut() {
            hr.read_exact(&mut b)?;
            *w = u64::from_le_bytes(b);
        }
        let got: [u8; 48] = hr.h.clone().finalize().into();
        let mut exp = [0u8; 48];
        hr.read_exact(&mut exp)?;
        if got != exp {
            return Err("hash mismatch, bloom filter corruption or wrong version".into());
        }
        Ok(Filter { bits, keys, m, n })
    }

    /// Go `UnmarshalBinary`.
    pub fn unmarshal_binary(data: &[u8]) -> Result<Filter, String> {
        let mut r = data;
        Filter::unmarshal_from_reader(&mut r)
    }

    /// Go `WriteTo`: the gzip compressed binary format.
    pub fn write_to<W: Write>(&self, w: W) -> io::Result<()> {
        let mut gz = flate2::write::GzEncoder::new(w, flate2::Compression::default());
        self.marshal_to_writer(&mut gz)?;
        gz.finish()?;
        Ok(())
    }

    /// Go `ReadFrom` (as a constructor): reads a gzip compressed filter.
    pub fn read_from<R: Read>(r: R) -> Result<Filter, String> {
        let mut gz = flate2::read::GzDecoder::new(r);
        Filter::unmarshal_from_reader(&mut gz)
    }

    /// Go `WriteFile`.
    pub fn write_file(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let f = std::fs::File::create(path)?;
        let mut w = io::BufWriter::new(f);
        self.write_to(&mut w)?;
        w.flush()
    }

    /// Go `ReadFile`.
    pub fn read_file(path: impl AsRef<Path>) -> Result<Filter, String> {
        let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        Filter::read_from(io::BufReader::new(f))
    }
}

/// Go `OptimalK`.
pub fn optimal_k(m: u64, max_n: u64) -> u64 {
    ((m as f64) * std::f64::consts::LN_2 / (max_n as f64)).ceil() as u64
}

/// Go `OptimalM`.
pub fn optimal_m(max_n: u64, p: f64) -> u64 {
    (-(max_n as f64) * p.ln() / (std::f64::consts::LN_2 * std::f64::consts::LN_2)).ceil() as u64
}
