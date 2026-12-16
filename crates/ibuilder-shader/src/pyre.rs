//! Python `re` patterns with back-references, compiled with `fancy-regex` (nxnative 34a7b06's new idioms: `float_add_msl`'s bounded loop, `first_store`'s bounded stores). The pattern
//! text is the Python's, with `(?P=name)` written as `\k<name>`. The texts these run on are SPIRV-Cross's ASCII MSL, where Python's and Rust's `\w` / `\d` / `\s` agree.
//!
//! A backtracking engine has a step budget the Python's has not: searched over a whole game shader, a pattern of many `[^;\n]+` runs and back-references ran out of it (Ocarina of Time).
//! So a multi-line idiom is never searched over the whole text: [`sub_lines`] tries it, anchored, at each line start where its first line can begin, on a window of a few more lines than
//! the idiom has (its lines cannot hold a newline: the match is the same as the Python's search, which can only match at a line start, leftmost first).
use fancy_regex::{Captures, Regex, RegexBuilder};

/// a Python pattern -> the fancy-regex one: `(?P=name)` -> `\k<name>`
pub fn translate(py: &str) -> String {
    let mut out = String::with_capacity(py.len());
    let mut rest = py;
    while let Some(i) = rest.find("(?P=") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 4..];
        let j = tail.find(')').expect("(?P= without )");
        out.push_str("\\k<");
        out.push_str(&tail[..j]);
        out.push('>');
        rest = &tail[j + 1..];
    }
    out.push_str(rest);
    out
}

pub fn compile(py: &str) -> Regex {
    RegexBuilder::new(&translate(py))
        .backtrack_limit(100_000_000)
        .build()
        .unwrap_or_else(|e| panic!("pattern {py:?}: {e}"))
}

/// `re.sub(pattern, f, text, flags=re.M)` for a pattern `re` that starts with `^` (written without `(?m)`: it is anchored at the start of the window) and spans at most `lines`
/// lines, none of whose parts can hold a newline but the pattern's own `\n`: tried at every line start (`starts(line)` first, a cheap test of the line), on that line and the
/// `lines - 1` after it. None when nothing was replaced by something else
pub fn sub_lines(
    re: &Regex,
    text: &str,
    lines: usize,
    starts: impl Fn(&str) -> bool,
    mut f: impl FnMut(&Captures<str>) -> String,
) -> Option<String> {
    let b = text.as_bytes();
    let mut out = String::new();
    let (mut at, mut p) = (0usize, 0usize);
    let mut changed = false;
    while p < b.len() {
        let eol = memchr::memchr(b'\n', &b[p..])
            .map(|i| p + i)
            .unwrap_or(b.len());
        if starts(&text[p..eol]) {
            // the window: this line and the next lines - 1 (each with its newline)
            let mut w = p;
            for _ in 0..lines {
                match memchr::memchr(b'\n', &b[w..]) {
                    Some(i) => w += i + 1,
                    None => {
                        w = b.len();
                        break;
                    }
                }
            }
            if let Some(c) = re.captures(&text[p..w]).expect("regex step budget")
                && let Some(m) = c.get(0)
                && m.start() == 0
            {
                let rep = f(&c);
                if rep != m.as_str() {
                    changed = true;
                }
                out.push_str(&text[at..p]);
                out.push_str(&rep);
                at = p + m.end();
                p = at;
                if m.end() == 0 {
                    p = eol + 1;
                }
                continue;
            }
        }
        p = eol + 1;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[at.min(text.len())..]);
    Some(out)
}

/// a named group's text, "" when it did not take part (Python's `m.group(n)` is None there; the callers test it as falsy)
pub fn g<'a>(c: &Captures<'a, str>, name: &str) -> &'a str {
    c.name(name).map(|m| m.as_str()).unwrap_or("")
}

/// whether a named group took part in the match
pub fn has(c: &Captures<str>, name: &str) -> bool {
    c.name(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backref_translation() {
        assert_eq!(translate(r"(?P<a>x)(?P=a)"), r"(?P<a>x)\k<a>");
        let re = compile(r"^(?P<i> *)a\n(?P=i)b$");
        assert!(re.is_match("  a\n  b").unwrap());
        assert!(!re.is_match("  a\n b").unwrap());
    }
    #[test]
    fn line_starts_only() {
        let re = compile(r"^(?P<i> *)a\n(?P=i)b\n");
        let t = "x a\n b\n  a\n  b\nz\n";
        let o = sub_lines(
            &re,
            t,
            2,
            |l| l.trim_start().starts_with('a'),
            |c| format!("{}AB\n", g(c, "i")),
        )
        .unwrap();
        assert_eq!(o, "x a\n b\n  AB\nz\n");
    }
}
