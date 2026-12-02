//! The subset of `github.com/olekukonko/tablewriter` v0.0.5 used by `InspectDatabase`:
//! default settings (all borders, auto formatted centered header and footer, default row
//! alignment where numbers are right aligned) for single line ASCII cells narrower than
//! the 30 column wrap width.

fn is_num_or_space(c: char) -> bool {
    c.is_ascii_digit() || c == ' '
}

/// `tablewriter.Title`.
fn title(name: &str) -> String {
    let orig_len = name.len();
    let mut rs: Vec<char> = name.chars().collect();
    let n = rs.len();
    for i in 0..n {
        match rs[i] {
            '_' => rs[i] = ' ',
            '.' => {
                if (i != 0 && !is_num_or_space(rs[i - 1])) || (i != n - 1 && !is_num_or_space(rs[i + 1])) {
                    rs[i] = ' ';
                }
            }
            _ => {}
        }
    }
    let s: String = rs.into_iter().collect();
    let mut s = s.trim().to_string();
    if s.is_empty() && orig_len > 0 {
        s = " ".to_string();
    }
    s.to_uppercase()
}

/// `tablewriter.Pad`: centered, extra space on the right.
fn pad_center(s: &str, width: usize) -> String {
    let w = s.chars().count();
    if width > w {
        let gap = width - w;
        let left = gap / 2;
        format!("{}{}{}", " ".repeat(left), s, " ".repeat(gap - left))
    } else {
        s.to_string()
    }
}

fn pad_right(s: &str, width: usize) -> String {
    let w = s.chars().count();
    if width > w {
        format!("{}{}", s, " ".repeat(width - w))
    } else {
        s.to_string()
    }
}

fn pad_left(s: &str, width: usize) -> String {
    let w = s.chars().count();
    if width > w {
        format!("{}{}", " ".repeat(width - w), s)
    } else {
        s.to_string()
    }
}

/// `^-?(?:\d{1,3}(?:,\d{3})*|\d+)(?:\.\d+)?$`
fn is_decimal(s: &str) -> bool {
    let s = s.trim();
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    if int.is_empty() {
        return false;
    }
    if int.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // grouped: 1-3 digits then (,ddd)*
    let mut parts = int.split(',');
    let first = parts.next().unwrap();
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    parts.all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Renders the table exactly as `table.Render()` with the default configuration.
pub fn render(header: &[&str], footer: &[String], rows: &[Vec<String>]) -> String {
    let ncols = header.len();
    // column widths over header, footer and rows
    let mut cs = vec![0usize; ncols];
    for (i, h) in header.iter().enumerate() {
        cs[i] = cs[i].max(h.chars().count());
    }
    for (i, f) in footer.iter().enumerate() {
        cs[i] = cs[i].max(f.chars().count());
    }
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            cs[i] = cs[i].max(c.chars().count());
        }
    }
    let line = |out: &mut String| {
        out.push('+');
        for v in &cs {
            out.push_str(&"-".repeat(v + 2));
            out.push('+');
        }
        out.push('\n');
    };
    let mut out = String::new();
    line(&mut out);
    // heading
    out.push('|');
    for (y, v) in cs.iter().enumerate() {
        let h = title(header.get(y).copied().unwrap_or(""));
        out.push_str(&format!(" {} |", pad_center(&h, *v)));
    }
    out.push('\n');
    line(&mut out);
    // rows
    for r in rows {
        for (y, v) in cs.iter().enumerate() {
            let s = r.get(y).map(String::as_str).unwrap_or("");
            out.push('|');
            out.push(' ');
            if is_decimal(s) {
                out.push_str(&pad_left(s, *v));
            } else {
                out.push_str(&pad_right(s, *v));
            }
            out.push(' ');
        }
        out.push_str("|\n");
    }
    line(&mut out);
    // footer
    if !footer.is_empty() {
        out.push('|');
        let mut erase_pad = vec![false; footer.len()];
        for (y, v) in cs.iter().enumerate() {
            let raw = footer.get(y).map(String::as_str).unwrap_or("");
            let f = title(raw);
            let mut pad = "|";
            if erase_pad.get(y).copied().unwrap_or(false) || f.is_empty() {
                pad = " ";
                if y < erase_pad.len() {
                    erase_pad[y] = true;
                }
            }
            out.push_str(&format!(" {} {}", pad_center(&f, *v), pad));
        }
        out.push('\n');
        // the closing rule: all borders enabled makes it identical to the other rules
        line(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal() {
        for ok in ["0", "12", "-3", "1,234", "12.5", "1234.56", "123,456,789"] {
            assert!(is_decimal(ok), "{ok}");
        }
        for bad in ["", "1.", ".5", "1,23", "1.50 KiB", "abc", "1,2345"] {
            assert!(!is_decimal(bad), "{bad}");
        }
    }

    #[test]
    fn titles() {
        assert_eq!(title("Database"), "DATABASE");
        assert_eq!(title(" "), " ");
        assert_eq!(title(""), "");
        assert_eq!(title("1.50 KiB"), "1.50 KIB");
    }
}
