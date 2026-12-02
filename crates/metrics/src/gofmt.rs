//! Go `fmt`/`strconv`/`encoding/json` number formatting used by the metrics writers.

fn exp_form(mant: &str, exp: i32) -> String {
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{mant}e{sign}{:02}", exp.abs())
}

/// `%v` of a float64: `%g` with the shortest representation that round-trips. Go uses the
/// exponent form when the decimal exponent is below -4 or at least 6 (so 100000 prints
/// plain and 1234567 prints as `1.234567e+06`).
pub fn fmt_v_f64(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let e = format!("{v:e}"); // shortest digits, e.g. "1.234567e6"
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    if !(-4..6).contains(&exp) {
        return exp_form(mant, exp);
    }
    format!("{v}")
}

/// `%.Nf`.
pub fn fmt_f(v: f64, prec: usize) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    format!("{v:.prec$}")
}

/// `%W.Pf`: right-aligned in `width`.
pub fn fmt_wf(v: f64, width: usize, prec: usize) -> String {
    format!("{:>width$}", fmt_f(v, prec))
}

/// `%Wd`.
pub fn fmt_wd(v: i64, width: usize) -> String {
    format!("{v:>width$}")
}

/// `strconv.FormatFloat(v, 'f', -1, 64)`.
pub fn format_f_shortest(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    if v == 0.0 && v.is_sign_negative() {
        return "-0".into();
    }
    format!("{v}")
}

/// `strconv.FormatFloat(v, 'g', -1, 64)` (what `expvar.Float` prints): same as `%v`.
pub fn format_g_shortest(v: f64) -> String {
    fmt_v_f64(v)
}

/// `encoding/json` float64 encoding; `None` for NaN/Inf (Go reports UnsupportedValueError).
pub fn json_f64(v: f64) -> Option<String> {
    if v.is_nan() || v.is_infinite() {
        return None;
    }
    let abs = v.abs();
    if abs != 0.0 && (abs < 1e-6 || abs >= 1e21) {
        let s = format!("{v:e}");
        let (mant, exp) = s.split_once('e').unwrap();
        let exp: i32 = exp.parse().unwrap();
        let tail = if exp < 0 { format!("e-{}", -exp) } else { format!("e+{:02}", exp) };
        return Some(format!("{mant}{tail}"));
    }
    if v == 0.0 && v.is_sign_negative() {
        return Some("-0".into());
    }
    Some(format!("{v}"))
}

/// `encoding/json` string encoding with HTML escaping (Go 1.20: control characters other
/// than `\n`, `\r`, `\t` use `\u00XX`).
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
