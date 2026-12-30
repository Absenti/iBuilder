//! Text to tokens. The messages are for the author of a reader (and for the person whose app refuses one): French, as `hc-ota`'s.

/// Where a reader's text is wrong
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub line: u32,
    pub msg: String,
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ligne {} : {}", self.line, self.msg)
    }
}
impl std::error::Error for SyntaxError {}

pub(crate) type P<T> = Result<T, SyntaxError>;

pub(crate) fn err<T>(line: u32, msg: impl Into<String>) -> P<T> {
    Err(SyntaxError {
        line,
        msg: msg.into(),
    })
}

/// How a value is written inside `f"..."`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fmt {
    /// `{x}`: a number in decimal, bytes as text
    Plain,
    /// `{x:x}`, `{x:#x}`, `{x:08x}`
    Hex { prefix: bool, width: u8 },
    /// `{b:hex}`: bytes in hexadecimal
    Bytes,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece {
    Lit(Vec<u8>),
    Code(Vec<Lexed>, Fmt),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    Id(String),
    Int(i64),
    Str(Vec<u8>),
    Format(Vec<Piece>),
    /// a sign
    S(&'static str),
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Lexed {
    pub line: u32,
    pub tok: Tok,
}

/// the signs, the longest first
const SIGNS: [&str; 34] = [
    "..", "->", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+", "-", "*", "/", "%", "&", "|",
    "^", "<", ">", "!", "=", "(", ")", "[", "]", "{", "}", ",", ":", ";", "~", "?", ".",
];

pub(crate) fn lex(text: &str) -> P<Vec<Lexed>> {
    let mut out = lex_from(text, 1, true)?;
    let line = out.last().map_or(1, |t| t.line);
    out.push(Lexed {
        line,
        tok: Tok::End,
    });
    Ok(out)
}

fn lex_from(text: &str, mut line: u32, formats: bool) -> P<Vec<Lexed>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let (s, n) = string(&b[i + 1..], line)?;
                out.push(Lexed {
                    line,
                    tok: Tok::Str(s),
                });
                i += 1 + n;
            }
            b'f' if b.get(i + 1) == Some(&b'"') => {
                if !formats {
                    return err(line, "un texte f\"...\" dans un texte f\"...\"");
                }
                let (pieces, n) = format(text, i + 2, line)?;
                out.push(Lexed {
                    line,
                    tok: Tok::Format(pieces),
                });
                i += 2 + n;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let word: String = text[start..i].chars().filter(|&c| c != '_').collect();
                let v = match word.strip_prefix("0x") {
                    Some(h) => i64::from_str_radix(h, 16),
                    None => word.parse(),
                };
                match v {
                    Ok(v) => out.push(Lexed {
                        line,
                        tok: Tok::Int(v),
                    }),
                    Err(_) => {
                        return err(line, format!("nombre refusé : {}", &text[start..i]));
                    }
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Lexed {
                    line,
                    tok: Tok::Id(text[start..i].to_string()),
                });
            }
            _ => {
                let Some(s) = SIGNS.iter().find(|s| b[i..].starts_with(s.as_bytes())) else {
                    let c = text[i..].chars().next().unwrap_or('?');
                    return err(line, format!("signe inconnu : {c:?}"));
                };
                out.push(Lexed {
                    line,
                    tok: Tok::S(s),
                });
                i += s.len();
            }
        }
    }
    Ok(out)
}

fn hexdigit(c: u8) -> Option<u8> {
    char::from(c).to_digit(16).map(|d| d as u8)
}

/// one escape after a backslash: its byte and how many characters it took
fn escape(b: &[u8], line: u32) -> P<(u8, usize)> {
    Ok(match b.first() {
        Some(b'n') => (b'\n', 1),
        Some(b'r') => (b'\r', 1),
        Some(b't') => (b'\t', 1),
        Some(b'0') => (0, 1),
        Some(b'\\') => (b'\\', 1),
        Some(b'"') => (b'"', 1),
        Some(b'{') => (b'{', 1),
        Some(b'}') => (b'}', 1),
        Some(b'x') => match (
            b.get(1).copied().and_then(hexdigit),
            b.get(2).copied().and_then(hexdigit),
        ) {
            (Some(h), Some(l)) => (h << 4 | l, 3),
            _ => {
                return err(line, "\\x attend deux chiffres hexadécimaux, comme \\x1f");
            }
        },
        _ => {
            return err(
                line,
                "échappement inconnu (\\n \\r \\t \\0 \\\\ \\\" \\{ \\} \\xNN)",
            );
        }
    })
}

/// the bytes of a string whose opening quote was read, and how many characters it took (the closing quote with them)
fn string(b: &[u8], line: u32) -> P<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        match b.get(i) {
            None | Some(b'\n') => return err(line, "texte sans guillemet de fin"),
            Some(b'"') => return Ok((out, i + 1)),
            Some(b'\\') => {
                let (c, n) = escape(&b[i + 1..], line)?;
                out.push(c);
                i += 1 + n;
            }
            Some(&c) => {
                out.push(c);
                i += 1;
            }
        }
    }
}

/// the pieces of `f"..."` from `start` (after the quote), and how many characters it took
fn format(text: &str, start: usize, line: u32) -> P<(Vec<Piece>, usize)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut lit = Vec::new();
    let mut i = start;
    loop {
        match b.get(i) {
            None | Some(b'\n') => return err(line, "texte f\"...\" sans guillemet de fin"),
            Some(b'"') => {
                if !lit.is_empty() {
                    out.push(Piece::Lit(lit));
                }
                return Ok((out, i + 1 - start));
            }
            Some(b'\\') => {
                let (c, n) = escape(&b[i + 1..], line)?;
                lit.push(c);
                i += 1 + n;
            }
            Some(b'{') => {
                let mut e = i + 1;
                while e < b.len() && !matches!(b[e], b'}' | b'"' | b'\n' | b'{') {
                    e += 1;
                }
                if b.get(e) != Some(&b'}') {
                    return err(line, "accolade sans fin dans un texte f\"...\"");
                }
                let inner = &text[i + 1..e];
                let (code, fmt) = match inner.rsplit_once(':') {
                    Some((c, f)) => (c, spec(f, line)?),
                    None => (inner, Fmt::Plain),
                };
                let mut toks = lex_from(code, line, false)?;
                if toks.is_empty() {
                    return err(line, "accolades vides dans un texte f\"...\"");
                }
                toks.push(Lexed {
                    line,
                    tok: Tok::End,
                });
                if !lit.is_empty() {
                    out.push(Piece::Lit(std::mem::take(&mut lit)));
                }
                out.push(Piece::Code(toks, fmt));
                i = e + 1;
            }
            Some(&c) => {
                lit.push(c);
                i += 1;
            }
        }
    }
}

fn spec(s: &str, line: u32) -> P<Fmt> {
    if s == "hex" {
        return Ok(Fmt::Bytes);
    }
    let (prefix, rest) = match s.strip_prefix('#') {
        Some(r) => (true, r),
        None => (false, s),
    };
    if let Some(w) = rest.strip_suffix('x') {
        let width = match w {
            "" => Some(0),
            _ => w
                .strip_prefix('0')
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| *n <= 16),
        };
        if let Some(width) = width {
            return Ok(Fmt::Hex { prefix, width });
        }
    }
    err(line, format!("format inconnu : {s:?} (x, #x, 08x, hex)"))
}

/// The tokens as one text: what a reader's digest covers. Comments, blanks and line breaks are not in it.
pub(crate) fn canonical(toks: &[Lexed]) -> String {
    let mut s = String::new();
    for t in toks {
        write_tok(&mut s, &t.tok);
        s.push('\n');
    }
    s
}

fn write_tok(s: &mut String, t: &Tok) {
    use std::fmt::Write;
    // writing to a String does not fail
    let _ = match t {
        Tok::Id(x) => write!(s, "i {x}"),
        Tok::Int(n) => write!(s, "n {n}"),
        Tok::Str(b) => write!(s, "s {b:02x?}"),
        Tok::S(x) => write!(s, "p {x}"),
        Tok::End => write!(s, "end"),
        Tok::Format(ps) => {
            s.push_str("f ");
            for p in ps {
                match p {
                    Piece::Lit(b) => {
                        let _ = write!(s, "[{b:02x?}]");
                    }
                    Piece::Code(ts, f) => {
                        let _ = write!(s, "<{f:?} ");
                        for t in ts {
                            write_tok(s, &t.tok);
                            s.push(' ');
                        }
                        s.push('>');
                    }
                }
            }
            Ok(())
        }
    };
}
