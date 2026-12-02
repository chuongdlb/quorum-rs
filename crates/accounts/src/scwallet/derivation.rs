//! Port of `github.com/status-im/keycard-go/derivationpath.Decode`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartingPoint {
    Master,
    Current,
    Parent,
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Start,
    Separator,
    Segment,
}

/// Go `Decode`: parses `m/44'/60'/0'/0/0` style paths (`m` master, `..` parent, `.`/none current).
pub(crate) fn decode(s: &str) -> Result<(StartingPoint, Vec<u32>), String> {
    let b = s.as_bytes();
    let mut pos = 0usize; // bytes consumed
    let mut start = StartingPoint::Current;
    let mut f = St::Start;
    let mut path: Vec<u32> = vec![];
    let mut token = String::new();
    let mut hardened = false;

    let save = |token: &mut String, hardened: &mut bool, path: &mut Vec<u32>, pos: &mut usize| -> Result<(), String> {
        if !token.is_empty() {
            let i: u64 = token.parse::<u64>().map_err(|_| format!("strconv.ParseUint: parsing {}: value out of range", format!("\"{}\"", token)))?;
            if i > u32::MAX as u64 {
                return Err(format!("strconv.ParseUint: parsing {}: value out of range", format!("\"{}\"", token)));
            }
            if i >= 0x80000000 {
                *pos -= token.len() - 1;
                return Err(format!("index must be lower than 2^31, got {}", i));
            }
            let mut i = i as u32;
            if *hardened {
                i += 0x80000000;
            }
            path.push(i);
        }
        token.clear();
        *hardened = false;
        Ok(())
    };
    let wrap = |pos: usize, e: String| format!("at position {}, {}", pos, e);

    loop {
        match f {
            St::Start => {
                if pos >= b.len() {
                    return Ok((start, path));
                }
                let c = b[pos];
                pos += 1;
                if c == b'm' {
                    start = StartingPoint::Master;
                    f = St::Separator;
                } else if c == b'.' {
                    if pos >= b.len() {
                        return Ok((start, path));
                    }
                    let c2 = b[pos];
                    pos += 1;
                    if c2 == b'.' {
                        f = St::Separator;
                        start = StartingPoint::Parent;
                    } else {
                        f = St::Separator;
                        start = StartingPoint::Current;
                        pos -= 1;
                    }
                } else {
                    f = St::Segment;
                    pos -= 1;
                }
            }
            St::Separator => {
                if pos >= b.len() {
                    return Ok((start, path));
                }
                let c = b[pos];
                pos += 1;
                if c == b'/' {
                    save(&mut token, &mut hardened, &mut path, &mut pos).map_err(|e| wrap(pos, e))?;
                    f = St::Segment;
                } else {
                    return Err(wrap(pos, format!("expected /, got {}", char::from(c))));
                }
            }
            St::Segment => {
                if pos >= b.len() {
                    if token.is_empty() {
                        return Err(wrap(pos, "expected number, got EOF".into()));
                    }
                    save(&mut token, &mut hardened, &mut path, &mut pos).map_err(|e| wrap(pos, e))?;
                    return Ok((start, path));
                }
                let c = b[pos];
                pos += 1;
                if !token.is_empty() && c == b'/' {
                    save(&mut token, &mut hardened, &mut path, &mut pos).map_err(|e| wrap(pos, e))?;
                    f = St::Segment;
                    continue;
                }
                if !token.is_empty() && c == b'\'' {
                    hardened = true;
                    f = St::Separator;
                    continue;
                }
                if !(0x30..=0x39).contains(&c) {
                    return Err(wrap(pos, format!("expected number, got {}", char::from(c))));
                }
                token.push(c as char);
            }
        }
    }
}
