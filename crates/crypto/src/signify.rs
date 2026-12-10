//! Go `crypto/signify`: create `signify`/minisign compatible signature files (`SignFile`).

use ed25519_dalek::{Signer, SigningKey};
use std::path::Path;

/// Errors; `Display` equals the Go error strings where they are produced by this package.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("incorrect key header")]
    InvalidKeyHeader,
    #[error("invalid, key length != 104")]
    InvalidKeyLength,
    #[error("untrusted comment must not contain newline")]
    UntrustedCommentNewline,
    #[error("trusted comment must not contain newline")]
    TrustedCommentNewline,
    /// Go `base64.CorruptInputError`.
    #[error("illegal base64 data at input byte {0}")]
    Base64(usize),
    /// Go `ed25519.Sign` would sign with a mismatched public key half; refuse instead.
    #[error("ed25519: private key public half does not match seed")]
    KeyMismatch,
    /// I/O error rendered like Go's `*PathError` (`open <path>: <reason>`).
    #[error("{0}")]
    Io(String),
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64 encoding.
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for c in data.chunks(3) {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(v >> 18) as usize & 63] as char);
        out.push(B64[(v >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(v >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[v as usize & 63] as char } else { '=' });
    }
    out
}

fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Go `base64.StdEncoding.DecodeString` (padded, non-strict, ignores `\r` and `\n`), with Go's
/// `CorruptInputError` offsets.
pub fn base64_decode(src: &[u8]) -> Result<Vec<u8>, usize> {
    let mut dst = Vec::with_capacity(src.len() / 4 * 3);
    let mut si = 0usize;
    while si < src.len() {
        // decodeQuantum
        let mut dbuf = [0u8; 4];
        let mut dlen = 4usize;
        let mut err: Option<usize> = None;
        let mut j = 0usize;
        while j < 4 {
            if si == src.len() {
                match j {
                    0 => return Ok(dst),
                    // padChar != NoPadding: any short quantum is corrupt
                    _ => return Err(si - j),
                }
            }
            let c = src[si];
            si += 1;
            if let Some(v) = b64_val(c) {
                dbuf[j] = v;
                j += 1;
                continue;
            }
            if c == b'\n' || c == b'\r' {
                continue;
            }
            if c != b'=' {
                return Err(si - 1);
            }
            match j {
                0 | 1 => return Err(si - 1),
                2 => {
                    while si < src.len() && (src[si] == b'\n' || src[si] == b'\r') {
                        si += 1;
                    }
                    if si == src.len() {
                        return Err(src.len());
                    }
                    if src[si] != b'=' {
                        return Err(si - 1);
                    }
                    si += 1;
                }
                _ => {}
            }
            while si < src.len() && (src[si] == b'\n' || src[si] == b'\r') {
                si += 1;
            }
            if si < src.len() {
                err = Some(si);
            }
            dlen = j;
            break;
        }
        let val = (dbuf[0] as u32) << 18 | (dbuf[1] as u32) << 12 | (dbuf[2] as u32) << 6 | dbuf[3] as u32;
        let b = [(val >> 16) as u8, (val >> 8) as u8, val as u8];
        dst.extend_from_slice(&b[..dlen - 1]);
        if let Some(e) = err {
            return Err(e);
        }
    }
    Ok(dst)
}

struct ParsedKey {
    signing: SigningKey,
    header: [u8; 2],
    key_num: [u8; 8],
}

fn parse_private_key(key: &str) -> Result<ParsedKey, Error> {
    let keydata = base64_decode(key.as_bytes()).map_err(Error::Base64)?;
    if keydata.len() != 104 {
        return Err(Error::InvalidKeyLength);
    }
    if &keydata[..2] != b"Ed" {
        return Err(Error::InvalidKeyHeader);
    }
    let mut pair = [0u8; 64];
    pair.copy_from_slice(&keydata[40..]);
    let signing = SigningKey::from_keypair_bytes(&pair).map_err(|_| Error::KeyMismatch)?;
    Ok(ParsedKey { signing, header: [keydata[0], keydata[1]], key_num: keydata[32..40].try_into().unwrap() })
}

fn go_io_error(op: &str, path: &Path, e: &std::io::Error) -> Error {
    use std::io::ErrorKind::*;
    let why = match e.kind() {
        NotFound => "no such file or directory".to_string(),
        PermissionDenied => "permission denied".to_string(),
        _ => e.to_string(),
    };
    Error::Io(format!("{op} {}: {why}", path.display()))
}

/// Go `SignFile`: sign the contents of `input` with the base64 `signify` private `key` and
/// write the armored signature to `output` (mode 0644).
///
/// Empty comments get Go's defaults (`verify with <input>.pub`, `timestamp:<unix seconds>`).
pub fn sign_file(
    input: &str,
    output: &str,
    key: &str,
    untrusted_comment: &str,
    trusted_comment: &str,
) -> Result<(), Error> {
    if untrusted_comment.contains('\n') {
        return Err(Error::UntrustedCommentNewline);
    }
    if trusted_comment.contains('\n') {
        return Err(Error::TrustedCommentNewline);
    }
    let untrusted = if untrusted_comment.is_empty() {
        format!("verify with {input}.pub")
    } else {
        untrusted_comment.to_string()
    };
    let trusted = if trusted_comment.is_empty() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("timestamp:{now}")
    } else {
        trusted_comment.to_string()
    };

    let filedata = std::fs::read(input).map_err(|e| go_io_error("open", Path::new(input), &e))?;
    let k = parse_private_key(key)?;

    let raw_sig = k.signing.sign(&filedata).to_bytes();
    let mut data_sig = Vec::with_capacity(2 + 8 + 64);
    data_sig.extend_from_slice(&k.header);
    data_sig.extend_from_slice(&k.key_num);
    data_sig.extend_from_slice(&raw_sig);

    let mut comment_input = Vec::with_capacity(64 + trusted.len());
    comment_input.extend_from_slice(&raw_sig);
    comment_input.extend_from_slice(trusted.as_bytes());
    let comment_sig = k.signing.sign(&comment_input).to_bytes();

    let out = format!(
        "untrusted comment: {}\n{}\ntrusted comment: {}\n{}\n",
        untrusted,
        base64_encode(&data_sig),
        trusted,
        base64_encode(&comment_sig)
    );
    write_file(output, out.as_bytes())
}

fn write_file(path: &str, data: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    let mut f = opts.open(path).map_err(|e| go_io_error("open", Path::new(path), &e))?;
    f.write_all(data).map_err(|e| go_io_error("write", Path::new(path), &e))
}
