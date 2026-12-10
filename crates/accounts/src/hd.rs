//! Port of `accounts/hd.go`.

use crate::error::Error;
use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};
use std::fmt;

/// Go `DerivationPath`: the components of a hierarchical deterministic wallet derivation path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct DerivationPath(pub Vec<u32>);

/// Go `DefaultRootDerivationPath`: the root path to which custom derivation endpoints are appended.
pub const DEFAULT_ROOT_DERIVATION_PATH: [u32; 4] = [0x80000000 + 44, 0x80000000 + 60, 0x80000000, 0];
/// Go `DefaultBaseDerivationPath`.
pub const DEFAULT_BASE_DERIVATION_PATH: [u32; 5] = [0x80000000 + 44, 0x80000000 + 60, 0x80000000, 0, 0];
/// Go `LegacyLedgerBaseDerivationPath`.
pub const LEGACY_LEDGER_BASE_DERIVATION_PATH: [u32; 4] = [0x80000000 + 44, 0x80000000 + 60, 0x80000000, 0];

/// Go `new(big.Int).SetString(s, 0)`: optional sign, `0x`/`0b`/`0o`/leading-`0` base prefixes
/// and `_` separators between digits (nat.scan with base 0).
pub fn go_big_set_string0(s: &str) -> Option<BigInt> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        neg = b[i] == b'-';
        i += 1;
    }
    let mut base = 10u32;
    let mut prefix = 0u8;
    let mut count = 0usize;
    let mut prev = b'.';
    if i < b.len() && b[i] == b'0' {
        prev = b'0';
        count = 1;
        i += 1;
        if i < b.len() {
            match b[i] {
                b'b' | b'B' => {
                    base = 2;
                    prefix = b'b';
                }
                b'o' | b'O' => {
                    base = 8;
                    prefix = b'o';
                }
                b'x' | b'X' => {
                    base = 16;
                    prefix = b'x';
                }
                _ => {
                    base = 8;
                    prefix = b'0';
                }
            }
            if prefix != 0 {
                count = 0;
                if prefix != b'0' {
                    i += 1;
                }
            }
        }
    }
    let mut inval_sep = false;
    let mut digits: Vec<u8> = Vec::new();
    while i < b.len() {
        let ch = b[i];
        if ch == b'_' {
            if prev != b'0' {
                inval_sep = true;
            }
            prev = b'_';
        } else {
            match (ch as char).to_digit(36) {
                Some(d) if d < base => {
                    prev = b'0';
                    count += 1;
                    digits.push(ch);
                }
                _ => break,
            }
        }
        i += 1;
    }
    let mut zero_only = false;
    if count == 0 {
        if prefix == b'0' {
            // only the octal prefix 0 (possibly followed by separators): decimal 0
            zero_only = true;
        } else {
            return None;
        }
    }
    if prev == b'_' || inval_sep {
        return None;
    }
    if i != b.len() {
        return None;
    }
    if zero_only || digits.is_empty() {
        return Some(BigInt::zero());
    }
    let mag = num_bigint::BigUint::parse_bytes(&digits, base)?;
    Some(BigInt::from_biguint(if neg { Sign::Minus } else { Sign::Plus }, mag))
}

/// Go `ParseDerivationPath`.
pub fn parse_derivation_path(path: &str) -> Result<DerivationPath, Error> {
    let mut result: Vec<u32> = Vec::new();
    let mut components: Vec<&str> = path.split('/').collect();
    if components[0].trim().is_empty() {
        return Err(Error::other("ambiguous path: use 'm/' prefix for absolute paths, or no leading '/' for relative ones"));
    } else if components[0].trim() == "m" {
        components.remove(0);
    } else {
        result.extend_from_slice(&DEFAULT_ROOT_DERIVATION_PATH);
    }
    if components.is_empty() {
        return Err(Error::other("empty derivation path"));
    }
    for component in components {
        let mut component = component.trim();
        let mut value: u32 = 0;
        if let Some(stripped) = component.strip_suffix('\'') {
            value = 0x80000000;
            component = stripped.trim();
        }
        let bigval = go_big_set_string0(component).ok_or_else(|| Error::Other(format!("invalid component: {}", component)))?;
        let max = u32::MAX - value;
        if bigval.sign() == Sign::Minus || bigval > BigInt::from(max) {
            if value == 0 {
                return Err(Error::Other(format!("component {} out of allowed range [0, {}]", bigval, max)));
            }
            return Err(Error::Other(format!("component {} out of allowed hardened range [0, {}]", bigval, max)));
        }
        value += bigval.to_u32().expect("checked range");
        result.push(value);
    }
    Ok(DerivationPath(result))
}

impl fmt::Display for DerivationPath {
    /// Go `String`: the canonical string representation (`m/44'/60'/0'/0`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut result = String::from("m");
        for &component in &self.0 {
            let (c, hardened) = if component >= 0x80000000 { (component - 0x80000000, true) } else { (component, false) };
            result.push_str(&format!("/{}", c));
            if hardened {
                result.push('\'');
            }
        }
        f.write_str(&result)
    }
}

impl serde::Serialize for DerivationPath {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> serde::Deserialize<'de> for DerivationPath {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        parse_derivation_path(&s).map_err(|e| serde::de::Error::custom(e.to_string()))
    }
}

impl std::ops::Deref for DerivationPath {
    type Target = [u32];
    fn deref(&self) -> &[u32] {
        &self.0
    }
}

/// Go `DefaultIterator`: iterates over the last component of the path starting at `base`.
pub fn default_iterator(base: &[u32]) -> impl FnMut() -> DerivationPath {
    let mut path = base.to_vec();
    let n = path.len() - 1;
    path[n] = path[n].wrapping_sub(1);
    move || {
        let n = path.len() - 1;
        path[n] = path[n].wrapping_add(1);
        DerivationPath(path.clone())
    }
}

/// Go `LedgerLiveIterator`: iterates over the third component (the account) of the path.
pub fn ledger_live_iterator(base: &[u32]) -> impl FnMut() -> DerivationPath {
    let mut path = base.to_vec();
    path[2] = path[2].wrapping_sub(1);
    move || {
        path[2] = path[2].wrapping_add(1);
        DerivationPath(path.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u32 = 0x80000000;

    /// Go `TestHDPathParsing`.
    #[test]
    fn hd_path_parsing() {
        let p = |v: &[u32]| Some(DerivationPath(v.to_vec()));
        let tests: Vec<(&str, Option<DerivationPath>)> = vec![
            ("m/44'/60'/0'/0", p(&[H + 44, H + 60, H, 0])),
            ("m/44'/60'/0'/128", p(&[H + 44, H + 60, H, 128])),
            ("m/44'/60'/0'/0'", p(&[H + 44, H + 60, H, H])),
            ("m/44'/60'/0'/128'", p(&[H + 44, H + 60, H, H + 128])),
            ("m/2147483692/2147483708/2147483648/0", p(&[H + 44, H + 60, H, 0])),
            ("m/2147483692/2147483708/2147483648/2147483648", p(&[H + 44, H + 60, H, H])),
            ("0", p(&[H + 44, H + 60, H, 0, 0])),
            ("128", p(&[H + 44, H + 60, H, 0, 128])),
            ("0'", p(&[H + 44, H + 60, H, 0, H])),
            ("128'", p(&[H + 44, H + 60, H, 0, H + 128])),
            ("2147483648", p(&[H + 44, H + 60, H, 0, H])),
            ("m/0x2C'/0x3c'/0x00'/0x00", p(&[H + 44, H + 60, H, 0])),
            ("m/0x2C'/0x3c'/0x00'/0x80", p(&[H + 44, H + 60, H, 128])),
            ("m/0x2C'/0x3c'/0x00'/0x00'", p(&[H + 44, H + 60, H, H])),
            ("m/0x2C'/0x3c'/0x00'/0x80'", p(&[H + 44, H + 60, H, H + 128])),
            ("m/0x8000002C/0x8000003c/0x80000000/0x00", p(&[H + 44, H + 60, H, 0])),
            ("m/0x8000002C/0x8000003c/0x80000000/0x80000000", p(&[H + 44, H + 60, H, H])),
            ("0x00", p(&[H + 44, H + 60, H, 0, 0])),
            ("0x80", p(&[H + 44, H + 60, H, 0, 128])),
            ("0x00'", p(&[H + 44, H + 60, H, 0, H])),
            ("0x80'", p(&[H + 44, H + 60, H, 0, H + 128])),
            ("0x80000000", p(&[H + 44, H + 60, H, 0, H])),
            ("\tm  /   44\t\t\t'\n/\n   60\t\n\n\t'   /\n0 ' /\t\t\t0", p(&[H + 44, H + 60, H, 0])),
            ("", None),
            ("m", None),
            ("m/", None),
            ("/44'/60'/0'/0", None),
            ("m/2147483648'", None),
            ("m/-1'", None),
        ];
        for (i, (input, want)) in tests.iter().enumerate() {
            let got = parse_derivation_path(input);
            assert_eq!(got.as_ref().ok(), want.as_ref(), "test {i} ({input:?}): {got:?}");
        }
    }

    #[test]
    fn set_string_base0() {
        let v = |s: &str| go_big_set_string0(s).map(|b| b.to_string());
        assert_eq!(v("0"), Some("0".into()));
        assert_eq!(v("00"), Some("0".into()));
        assert_eq!(v("010"), Some("8".into()));
        assert_eq!(v("0x10"), Some("16".into()));
        assert_eq!(v("0b101"), Some("5".into()));
        assert_eq!(v("0o17"), Some("15".into()));
        assert_eq!(v("1_0"), Some("10".into()));
        assert_eq!(v("_1"), None);
        assert_eq!(v("0x1_0"), Some("16".into()));
        assert_eq!(v("0_7"), Some("7".into()));
        assert_eq!(v("0x"), None);
        assert_eq!(v("0x_1"), Some("1".into()));
        assert_eq!(v("-5"), Some("-5".into()));
        assert_eq!(v("+5"), Some("5".into()));
        assert_eq!(v(""), None);
        assert_eq!(v("08"), None);
        assert_eq!(v("0x1__0"), None);
        assert_eq!(v("0x1_"), None);
        assert_eq!(v("abc"), None);
    }

    /// Go `TestHdPathIteration`.
    #[test]
    fn hd_path_iteration() {
        let check = |mut next: Box<dyn FnMut() -> DerivationPath>, want: &[&str]| {
            for (i, w) in want.iter().enumerate() {
                assert_eq!(next().to_string(), *w, "step {i}");
            }
        };
        check(
            Box::new(default_iterator(&DEFAULT_BASE_DERIVATION_PATH)),
            &["m/44'/60'/0'/0/0", "m/44'/60'/0'/0/1", "m/44'/60'/0'/0/2", "m/44'/60'/0'/0/3", "m/44'/60'/0'/0/4"],
        );
        check(
            Box::new(default_iterator(&LEGACY_LEDGER_BASE_DERIVATION_PATH)),
            &["m/44'/60'/0'/0", "m/44'/60'/0'/1", "m/44'/60'/0'/2"],
        );
        check(
            Box::new(ledger_live_iterator(&DEFAULT_BASE_DERIVATION_PATH)),
            &["m/44'/60'/0'/0/0", "m/44'/60'/1'/0/0", "m/44'/60'/2'/0/0", "m/44'/60'/3'/0/0"],
        );
    }
}
