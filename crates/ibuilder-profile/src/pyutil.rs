//! Python string / number semantics shared by the ports.

pub use hc_core::text::{is_py_space, splitlines as py_splitlines};

pub fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub fn py_lstrip(s: &str) -> &str {
    s.trim_start_matches(is_py_space)
}

pub fn py_split_ws(s: &str) -> Vec<&str> {
    s.split(is_py_space).filter(|p| !p.is_empty()).collect()
}

/// Python's `repr()` of a str.
pub fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut o = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c == q => {
                o.push('\\');
                o.push(c)
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                o.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

/// `int(s, 0)`: optional sign, `0x`/`0o`/`0b` prefixes, decimal without leading zeros, `_` between digits.
pub fn py_int0(s: &str) -> Option<i128> {
    let t = py_strip(s);
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let lower = t.to_ascii_lowercase();
    let (radix, digits) = if let Some(r) = lower.strip_prefix("0x") {
        (16, r.to_string())
    } else if let Some(r) = lower.strip_prefix("0o") {
        (8, r.to_string())
    } else if let Some(r) = lower.strip_prefix("0b") {
        (2, r.to_string())
    } else {
        (10, lower)
    };
    let digits = if radix == 10 {
        digits
    } else {
        digits.strip_prefix('_').unwrap_or(&digits).to_string() // 0x_ff is legal
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    if radix == 10 && clean.len() > 1 && clean.starts_with('0') && clean.chars().any(|c| c != '0') {
        return None; // "010" is not a valid base-0 literal
    }
    let v = i128::from_str_radix(&clean, radix).ok()?;
    Some(if neg { -v } else { v })
}

/// `f'{v:#x}'`
pub fn hex(v: i128) -> String {
    if v < 0 {
        format!("-{:#x}", -v)
    } else {
        format!("{v:#x}")
    }
}

/// Floor division like Python's `//`.
pub fn floordiv(a: i128, b: i128) -> i128 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn int0() {
        assert_eq!(py_int0("0x140000000"), Some(0x140000000));
        assert_eq!(py_int0(" 12 "), Some(12));
        assert_eq!(py_int0("0"), Some(0));
        assert_eq!(py_int0("00"), Some(0));
        assert_eq!(py_int0("010"), None);
        assert_eq!(py_int0("1_000"), Some(1000));
        assert_eq!(py_int0("0o17"), Some(15));
        assert_eq!(py_int0("-0x10"), Some(-16));
        assert_eq!(py_int0(""), None);
        assert_eq!(py_int0("0x"), None);
    }
    #[test]
    fn floor() {
        assert_eq!(floordiv(-7, 2), -4);
        assert_eq!(floordiv(7, 2), 3);
        assert_eq!(-floordiv(-(5i128), 2), 3); // ceil(5 / 2)
    }
}
