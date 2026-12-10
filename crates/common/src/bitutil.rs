//! Port of `common/bitutil`: bitwise operations on byte slices and the sparse-bitset
//! compression used by the bloom bits index (`bitutil.go`, `compress.go`).

/// Errors of [`decompress_bytes`] (same messages as the Go sentinel errors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Go `errMissingData`.
    #[error("missing bytes on input")]
    MissingData,
    /// Go `errUnreferencedData`.
    #[error("extra bytes on input")]
    UnreferencedData,
    /// Go `errExceededTarget`.
    #[error("target data size exceeded")]
    ExceededTarget,
    /// Go `errZeroContent`.
    #[error("zero byte in input content")]
    ZeroContent,
}

macro_rules! bitop {
    ($(#[$m:meta])* $name:ident, $safe:ident, $op:tt) => {
        $(#[$m])*
        ///
        /// Writes `a[i] op b[i]` into `dst[i]` for `i < min(len(a), len(b))` and returns that
        /// count. Panics if `dst` is shorter than that count (as the Go version does).
        pub fn $name(dst: &mut [u8], a: &[u8], b: &[u8]) -> usize {
            let n = a.len().min(b.len());
            let (dst, a, b) = (&mut dst[..n], &a[..n], &b[..n]);
            // word-at-a-time main loop (what Go's unaligned fast path does), then the tail
            let mut dc = dst.chunks_exact_mut(8);
            let mut ac = a.chunks_exact(8);
            let mut bc = b.chunks_exact(8);
            for ((d, x), y) in (&mut dc).zip(&mut ac).zip(&mut bc) {
                let w = u64::from_ne_bytes(x.try_into().unwrap()) $op u64::from_ne_bytes(y.try_into().unwrap());
                d.copy_from_slice(&w.to_ne_bytes());
            }
            for ((d, x), y) in dc.into_remainder().iter_mut().zip(ac.remainder()).zip(bc.remainder()) {
                *d = *x $op *y;
            }
            n
        }

        /// Byte-at-a-time reference implementation (Go `safe*Bytes`).
        #[allow(dead_code)]
        pub(crate) fn $safe(dst: &mut [u8], a: &[u8], b: &[u8]) -> usize {
            let n = a.len().min(b.len());
            for i in 0..n {
                dst[i] = a[i] $op b[i];
            }
            n
        }
    };
}

bitop!(
    /// Go `XORBytes`: bitwise XOR of two byte slices.
    xor_bytes, safe_xor_bytes, ^
);
bitop!(
    /// Go `ANDBytes`: bitwise AND of two byte slices.
    and_bytes, safe_and_bytes, &
);
bitop!(
    /// Go `ORBytes`: bitwise OR of two byte slices.
    or_bytes, safe_or_bytes, |
);

/// Go `TestBytes`: reports whether any bit in `p` is set.
pub fn test_bytes(p: &[u8]) -> bool {
    let mut chunks = p.chunks_exact(8);
    for c in &mut chunks {
        if u64::from_ne_bytes(c.try_into().unwrap()) != 0 {
            return true;
        }
    }
    chunks.remainder().iter().any(|&b| b != 0)
}

#[allow(dead_code)]
pub(crate) fn safe_test_bytes(p: &[u8]) -> bool {
    p.iter().any(|&b| b != 0)
}

/// Go `CompressBytes`: the bitset encoding of `data` if it is shorter than the input,
/// otherwise a copy of the input.
pub fn compress_bytes(data: &[u8]) -> Vec<u8> {
    let out = bitset_encode_bytes(data);
    if out.len() < data.len() {
        out
    } else {
        data.to_vec()
    }
}

/// Go `bitsetEncodeBytes`: recursive sparse bitset encoding.
pub fn bitset_encode_bytes(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return Vec::new();
    }
    if data.len() == 1 {
        if data[0] == 0 {
            return Vec::new();
        }
        return data.to_vec();
    }
    let mut non_zero_bitset = vec![0u8; (data.len() + 7) / 8];
    let mut non_zero_bytes = Vec::with_capacity(data.len());
    for (i, &b) in data.iter().enumerate() {
        if b != 0 {
            non_zero_bytes.push(b);
            non_zero_bitset[i / 8] |= 1 << (7 - i % 8) as u8;
        }
    }
    if non_zero_bytes.is_empty() {
        return Vec::new();
    }
    let mut out = bitset_encode_bytes(&non_zero_bitset);
    out.extend_from_slice(&non_zero_bytes);
    out
}

/// Go `DecompressBytes`: inverse of [`compress_bytes`] for a known target size.
pub fn decompress_bytes(data: &[u8], target: usize) -> Result<Vec<u8>, Error> {
    if data.len() > target {
        return Err(Error::ExceededTarget);
    }
    if data.len() == target {
        return Ok(data.to_vec());
    }
    bitset_decode_bytes(data, target)
}

/// Go `bitsetDecodeBytes`: decodes `data` into `target` bytes, requiring all input bytes
/// to be referenced by the bitset.
pub fn bitset_decode_bytes(data: &[u8], target: usize) -> Result<Vec<u8>, Error> {
    let (out, size) = bitset_decode_partial_bytes(data, target)?;
    if size != data.len() {
        return Err(Error::UnreferencedData);
    }
    Ok(out)
}

/// Go `bitsetDecodePartialBytes`: decodes the bitset-encoded prefix of `data` into
/// `target` bytes and returns it with the number of input bytes consumed.
pub fn bitset_decode_partial_bytes(data: &[u8], target: usize) -> Result<(Vec<u8>, usize), Error> {
    if target == 0 {
        return Ok((Vec::new(), 0));
    }
    let mut decomp = vec![0u8; target];
    if data.is_empty() {
        return Ok((decomp, 0));
    }
    if target == 1 {
        decomp[0] = data[0];
        if data[0] != 0 {
            return Ok((decomp, 1));
        }
        return Ok((decomp, 0));
    }
    let (non_zero_bitset, mut ptr) = bitset_decode_partial_bytes(data, (target + 7) / 8)?;
    for i in 0..8 * non_zero_bitset.len() {
        if non_zero_bitset[i / 8] & (1 << (7 - i % 8) as u8) != 0 {
            if ptr >= data.len() {
                return Err(Error::MissingData);
            }
            if i >= decomp.len() {
                return Err(Error::ExceededTarget);
            }
            if data[ptr] == 0 {
                return Err(Error::ZeroContent);
            }
            decomp[i] = data[ptr];
            ptr += 1;
        }
    }
    Ok((decomp, ptr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hexutil;

    macro_rules! align_test {
        ($name:ident, $fast:ident, $safe:ident) => {
            #[test]
            fn $name() {
                for align_p in 0..2 {
                    for align_q in 0..2 {
                        for align_d in 0..2 {
                            let mut pbuf = vec![0u8; 1023];
                            let p = &mut pbuf[align_p..];
                            for (i, v) in p.iter_mut().enumerate() {
                                *v = i as u8;
                            }
                            let mut qbuf = vec![0u8; 1023];
                            let q = &mut qbuf[align_q..];
                            let ql = q.len();
                            for (i, v) in q.iter_mut().enumerate() {
                                *v = (ql - i) as u8;
                            }
                            let mut d1 = vec![0u8; 1023 + align_d];
                            let mut d2 = vec![0u8; 1023 + align_d];
                            $fast(&mut d1[align_d..], p, q);
                            $safe(&mut d2[align_d..], p, q);
                            assert_eq!(d1, d2);
                        }
                    }
                }
            }
        };
    }
    align_test!(xor, xor_bytes, safe_xor_bytes);
    align_test!(and, and_bytes, safe_and_bytes);
    align_test!(or, or_bytes, safe_or_bytes);

    #[test]
    fn test_test() {
        for align in 0..2 {
            let mut p = vec![0u8; 1023];
            p[100 + align] = 1;
            let p = &p[align..];
            assert_eq!(test_bytes(p), safe_test_bytes(p));
            assert!(test_bytes(p));
            let mut q = vec![0u8; 1023];
            *q.last_mut().unwrap() = 1;
            let q = &q[align..];
            assert_eq!(test_bytes(q), safe_test_bytes(q));
            assert!(test_bytes(q));
            assert!(!test_bytes(&vec![0u8; 1023][align..]));
            assert!(!test_bytes(&[]));
        }
    }

    #[test]
    fn bitops_semantics() {
        let a = [0xf0u8, 0x0f, 0xff, 0x00, 1, 2, 3, 4, 5, 6, 7];
        let b = [0xffu8, 0xff, 0x0f, 0x0f, 1, 1, 1, 1, 1, 1];
        let mut d = [0u8; 12];
        assert_eq!(xor_bytes(&mut d, &a, &b), 10);
        assert_eq!(&d[..10], &[0x0f, 0xf0, 0xf0, 0x0f, 0, 3, 2, 5, 4, 7]);
        assert_eq!(d[10], 0);
        assert_eq!(and_bytes(&mut d, &a, &b), 10);
        assert_eq!(&d[..4], &[0xf0, 0x0f, 0x0f, 0x00]);
        assert_eq!(or_bytes(&mut d, &a, &b), 10);
        assert_eq!(&d[..4], &[0xff, 0xff, 0xff, 0x0f]);
    }

    // ---- compress_test.go ----

    #[test]
    fn encoding_cycle() {
        let tests = [
            "0x000000000000000000",
            "0xef0400",
            "0xdf7070533534333636313639343638373532313536346c1bc33339343837313070706336343035336336346c65fefb3930393233383838ac2f65fefb",
            "0x7b64000000",
            "0x000034000000000000",
            "0x0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000f0000000000000000000",
            "0x4912385c0e7b64000000",
            "0x000034000000000000000000000000000000",
            "0x00",
            "0x000003e834ff7f0000",
            "0x0000",
            "0x0000000000000000000000000000000000000000000000000000000000ff00",
            "0x895f0c6a020f850c6a020f85f88df88d",
            "0xdf7070533534333636313639343638373432313536346c1bc3315aac2f65fefb",
            "0x0000000000",
            "0xdf70706336346c65fefb",
            "0x00006d643634000000",
            "0xdf7070533534333636313639343638373532313536346c1bc333393438373130707063363430353639343638373532313536346c1bc333393438336336346c65fe",
        ];
        for (i, tt) in tests.iter().enumerate() {
            let data = hexutil::decode(tt).unwrap();
            let proc = bitset_decode_bytes(&bitset_encode_bytes(&data), data.len()).unwrap_or_else(|e| panic!("test {i}: {e}"));
            assert_eq!(data, proc, "test {i}");
        }
    }

    #[test]
    fn decoding_cycle() {
        use Error::*;
        let tests: Vec<(usize, &str, Option<Error>)> = vec![
            (0, "0x", None),
            (0, "0x0020", Some(UnreferencedData)),
            (0, "0x30", Some(UnreferencedData)),
            (1, "0x00", Some(UnreferencedData)),
            (2, "0x07", Some(MissingData)),
            (1024, "0x8000", Some(ZeroContent)),
            (29490, "0x343137343733323134333839373334323073333930783e3078333930783e70706336346c65303e", Some(MissingData)),
            (59395, "0x00", Some(UnreferencedData)),
            (52574, "0x70706336346c65c0de", Some(ExceededTarget)),
            (42264, "0x07", Some(MissingData)),
            (52, "0xa5045bad48f4", Some(ExceededTarget)),
            (52574, "0xc0de", Some(MissingData)),
            (52574, "0x", None),
            (29490, "0x34313734373332313433383937333432307333393078073034333839373334323073333930783e3078333937333432307333393078073061333930783e70706336346c65303e", Some(MissingData)),
            (29491, "0x3973333930783e30783e", Some(MissingData)),
            (1024, "0x808080608080", None),
            (1024, "0x808470705e3632383337363033313434303137393130306c6580ef46806380635a80", None),
            (1024, "0x8080808070", None),
            (1024, "0x808070705e36346c6580ef46806380635a80", None),
            (1024, "0x80808046802680", None),
            (1024, "0x4040404035", None),
            (1024, "0x4040bf3ba2b3f684402d353234373438373934409fe5b1e7ada94ebfd7d0505e27be4035", None),
            (1024, "0x404040bf3ba2b3f6844035", None),
            (1024, "0x40402d35323437343837393440bfd7d0505e27be4035", None),
        ];
        for (i, (size, input, fail)) in tests.into_iter().enumerate() {
            let data = hexutil::decode(input).unwrap();
            match (bitset_decode_bytes(&data, size), fail) {
                (Ok(orig), None) => {
                    assert_eq!(bitset_encode_bytes(&orig), data, "test {i}: decompress/compress mismatch");
                }
                (Err(e), Some(f)) => assert_eq!(e, f, "test {i}"),
                (r, f) => panic!("test {i}: failure mismatch: have {r:?}, want {f:?}"),
            }
        }
    }

    #[test]
    fn compression() {
        let input = hexutil::decode("0x4912385c0e7b64000000").unwrap();
        let out = hexutil::decode("0x80fe4912385c0e7b64").unwrap();
        assert_eq!(compress_bytes(&input), out);
        assert_eq!(decompress_bytes(&out, input.len()).unwrap(), input);

        let input = hexutil::decode("0xdf7070533534333636313639343638373532313536346c1bc33339343837313070706336343035336336346c65fefb3930393233383838ac2f65fefb").unwrap();
        assert_eq!(compress_bytes(&input), input);
        assert_eq!(decompress_bytes(&input, input.len()).unwrap(), input);

        assert_eq!(decompress_bytes(&[0xc0, 0x01, 0x01], 2), Err(Error::ExceededTarget));
        assert_eq!(Error::MissingData.to_string(), "missing bytes on input");
    }

    // ---- differential vectors from the Go implementation ----

    #[derive(serde::Deserialize)]
    struct C {
        data: String,
        out: String,
    }
    #[derive(serde::Deserialize)]
    struct D {
        data: String,
        target: usize,
        out: Option<String>,
        err: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct All {
        compress: Vec<C>,
        decompress: Vec<D>,
    }

    #[test]
    fn go_differential() {
        let all: All = serde_json::from_str(include_str!("../tests/data/bitutil.json")).unwrap();
        assert!(all.compress.len() >= 1500 && all.decompress.len() >= 5000);
        for c in &all.compress {
            let data = hex::decode(&c.data).unwrap();
            assert_eq!(hex::encode(compress_bytes(&data)), c.out, "compress {}", c.data);
        }
        for d in &all.decompress {
            let data = hex::decode(&d.data).unwrap();
            match (decompress_bytes(&data, d.target), &d.out, &d.err) {
                (Ok(o), Some(want), None) => assert_eq!(hex::encode(o), *want, "decompress {} {}", d.data, d.target),
                (Err(e), None, Some(want)) => assert_eq!(e.to_string(), *want, "decompress {} {}", d.data, d.target),
                (r, o, e) => panic!("decompress {} {}: got {r:?}, want out={o:?} err={e:?}", d.data, d.target),
            }
        }
    }
}
