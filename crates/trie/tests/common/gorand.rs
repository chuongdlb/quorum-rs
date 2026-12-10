//! Port of Go's `math/rand` (Go 1.20, seeded `rngSource`): the Go test vectors depend on the
//! exact stream produced by `rand.New(rand.NewSource(seed))`.
#![allow(dead_code)]

#[path = "rng_cooked.rs"]
mod rng_cooked;
use rng_cooked::RNG_COOKED;

const RNG_LEN: usize = 607;
const RNG_TAP: usize = 273;
const INT32_MAX: i64 = (1 << 31) - 1;

fn seedrand(x: i32) -> i32 {
    const A: i32 = 48271;
    const Q: i32 = 44488;
    const R: i32 = 3399;
    let hi = x / Q;
    let lo = x % Q;
    let mut x = A.wrapping_mul(lo).wrapping_sub(R.wrapping_mul(hi));
    if x < 0 {
        x = x.wrapping_add(INT32_MAX as i32);
    }
    x
}

pub struct Rand {
    tap: isize,
    feed: isize,
    vec: Box<[i64; RNG_LEN]>,
    read_val: i64,
    read_pos: i8,
}

impl Rand {
    /// `rand.New(rand.NewSource(seed))`
    pub fn new(seed: i64) -> Rand {
        let mut r = Rand { tap: 0, feed: (RNG_LEN - RNG_TAP) as isize, vec: Box::new([0; RNG_LEN]), read_val: 0, read_pos: 0 };
        let mut seed = seed % INT32_MAX;
        if seed < 0 {
            seed += INT32_MAX;
        }
        if seed == 0 {
            seed = 89482311;
        }
        let mut x = seed as i32;
        for i in -20i32..RNG_LEN as i32 {
            x = seedrand(x);
            if i >= 0 {
                let mut u = (x as i64) << 40;
                x = seedrand(x);
                u ^= (x as i64) << 20;
                x = seedrand(x);
                u ^= x as i64;
                u ^= RNG_COOKED[i as usize];
                r.vec[i as usize] = u;
            }
        }
        r
    }

    pub fn uint64_raw(&mut self) -> u64 {
        self.tap -= 1;
        if self.tap < 0 {
            self.tap += RNG_LEN as isize;
        }
        self.feed -= 1;
        if self.feed < 0 {
            self.feed += RNG_LEN as isize;
        }
        let x = self.vec[self.feed as usize].wrapping_add(self.vec[self.tap as usize]);
        self.vec[self.feed as usize] = x;
        x as u64
    }

    pub fn int63(&mut self) -> i64 {
        (self.uint64_raw() & ((1u64 << 63) - 1)) as i64
    }

    pub fn uint32(&mut self) -> u32 {
        (self.int63() >> 31) as u32
    }

    pub fn uint64(&mut self) -> u64 {
        self.uint64_raw()
    }

    pub fn int31(&mut self) -> i32 {
        (self.int63() >> 32) as i32
    }

    pub fn int63n(&mut self, n: i64) -> i64 {
        assert!(n > 0);
        if n & (n - 1) == 0 {
            return self.int63() & (n - 1);
        }
        let max = ((1u64 << 63) - 1 - (1u64 << 63) % (n as u64)) as i64;
        let mut v = self.int63();
        while v > max {
            v = self.int63();
        }
        v % n
    }

    pub fn int31n(&mut self, n: i32) -> i32 {
        assert!(n > 0);
        if n & (n - 1) == 0 {
            return self.int31() & (n - 1);
        }
        let max = ((1u32 << 31) - 1 - (1u32 << 31) % (n as u32)) as i32;
        let mut v = self.int31();
        while v > max {
            v = self.int31();
        }
        v % n
    }

    pub fn intn(&mut self, n: usize) -> usize {
        assert!(n > 0);
        if n <= (1 << 31) - 1 {
            self.int31n(n as i32) as usize
        } else {
            self.int63n(n as i64) as usize
        }
    }

    pub fn read(&mut self, p: &mut [u8]) {
        for b in p.iter_mut() {
            if self.read_pos == 0 {
                self.read_val = self.int63();
                self.read_pos = 7;
            }
            *b = self.read_val as u8;
            self.read_val >>= 8;
            self.read_pos -= 1;
        }
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        self.read(&mut v);
        v
    }

    /// `Int()` (non-negative).
    pub fn int(&mut self) -> i64 {
        let u = self.int63() as u64;
        (u << 1 >> 1) as i64
    }

    /// `Shuffle` (Go 1.10+ algorithm using `int31n`-free fast path for n < 2^31).
    pub fn shuffle(&mut self, n: usize, mut swap: impl FnMut(usize, usize)) {
        let mut i = n.saturating_sub(1);
        while i > (1usize << 31) - 2 {
            let j = self.int63n(i as i64 + 1) as usize;
            swap(i, j);
            i -= 1;
        }
        while i > 0 {
            let j = self.int31n_fast((i + 1) as i32) as usize;
            swap(i, j);
            i -= 1;
        }
    }

    /// Go's unexported `int31n` (Lemire) used by `Shuffle` and `Perm`.
    fn int31n_fast(&mut self, n: i32) -> i32 {
        let mut v = self.uint32();
        let mut prod = (v as u64) * (n as u64);
        let mut low = prod as u32;
        if low < n as u32 {
            let thresh = (n as u32).wrapping_neg() % (n as u32);
            while low < thresh {
                v = self.uint32();
                prod = (v as u64) * (n as u64);
                low = prod as u32;
            }
        }
        (prod >> 32) as i32
    }

    /// `Perm(n)`.
    pub fn perm(&mut self, n: usize) -> Vec<usize> {
        let mut m = vec![0usize; n];
        for i in 0..n {
            let j = self.intn(i + 1);
            m[i] = m[j];
            m[j] = i;
        }
        m
    }
}
