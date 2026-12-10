//! Checks the Go `math/rand` port against the stream printed by Go 1.20
//! (program: scratch `randcheck`, see the expected lines below).
mod common;
use common::gorand::Rand;

const EXPECTED: &str = "0 8717895732742165505 1052117029 53 310570 12613765599614152010 1 1774932891286980153
78892ee285ece1511455780875 d64ee2d3d0 [5 8 7 6 2 3 0 4 1] 2142
1 5577006791947779410 4039455774 47 459963 3916589616287113937 4 605394647632969758
94d2c422acd208a0072939487f 6999eb9d18 [6 3 8 4 1 7 2 0 5] 3042
5 7414159922357799360 2231747673 89 148608 13644802013445723303 5 4325225712075265352
843049a995cbd0b80d23694897 467e10e43c [5 0 2 8 4 3 1 6 7] 2010
12345 7828158075477027098 2770717887 84 602716 525750559883141463 6 5662727732781342128
88d21d95aa7bedefc7f31b3573 1a3d297611 [8 4 0 2 6 7 5 1 3] 2385
-7 747107023976529931 3299085857 90 922176 2783162703872624372 1 5955702369077599753
9cf6475c9a022d4b032b724782 29627b1718 [3 7 6 8 1 0 5 4 2] 2993
";

#[test]
fn go_math_rand_stream() {
    let mut out = String::new();
    for seed in [0i64, 1, 5, 12345, -7] {
        let mut r = Rand::new(seed);
        let a = r.int63();
        let b = r.uint32();
        let c = r.intn(100);
        let d = r.intn(1 << 20);
        let e = r.uint64();
        let f = r.int31n(7);
        let g = r.int();
        out += &format!("{seed} {a} {b} {c} {d} {e} {f} {g}\n");
        let b1 = r.bytes(13);
        let b2 = r.bytes(5);
        let perm = r.perm(9);
        let h = r.intn(4096);
        let perm_s = perm.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(" ");
        out += &format!("{} {} [{}] {}\n", hex::encode(b1), hex::encode(b2), perm_s, h);
    }
    assert_eq!(out, EXPECTED);
}
