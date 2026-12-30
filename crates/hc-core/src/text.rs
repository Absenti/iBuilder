//! Découpage de texte sûr. Un identifiant, une empreinte, un nom de moteur ou un commit vient d'un argument FFI ou d'un
//! fichier de `Documents` (`state.json`, un marqueur `.unknown/<id>`, un `refresh.txt`, un `game.tsv`), donc jamais d'un
//! `&s[..n]` : l'indice d'octet peut tomber au milieu d'un caractère UTF-8 et faire paniquer le processus au lieu de rendre
//! un refus. Une seule copie pour tout le dépôt (`hc_ota::text` et `ibuilder_pipeline::util::head` la réexportent).

/// Les `n` premiers **caractères** de `s` (le tout quand il en a moins).
pub fn head(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Les `n` derniers **caractères** de `s` (le tout quand il en a moins).
pub fn tail(s: &str, n: usize) -> &str {
    let total = s.chars().count();
    let skip = total.saturating_sub(n);
    match s.char_indices().nth(skip) {
        Some((i, _)) => &s[i..],
        // `skip == total`: `n` is 0 (nothing to keep; the old copy returned the whole string) or `s` is empty
        None => &s[s.len()..],
    }
}

/// Python's `str.isspace()` of one character.
pub fn is_py_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{1f}'
            | ' '
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// `s.splitlines()`: line boundaries are \n \r \r\n \v \f \x1c \x1d \x1e \x85 \u2028 \u2029.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !brk {
            continue;
        }
        out.push(&s[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r'
            && let Some(&(j, '\n')) = it.peek()
        {
            it.next();
            end = j + 1;
        }
        start = end;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_never_lands_inside_a_character() {
        // 7 ASCII bytes then a 2-byte 'é': byte index 8 is INSIDE it (the old `&s[..8]` panicked)
        assert_eq!(head("aaaaaaaé", 8), "aaaaaaaé");
        assert_eq!(head("aaaaaaaé", 7), "aaaaaaa");
        assert_eq!(head("aaaaaaaé", 3), "aaa");
        assert_eq!(head("é", 8), "é");
        assert_eq!(head("", 8), "");
        assert_eq!(head("abc", 0), "");
        assert_eq!(tail("aaaaaaaééééééé", 8), "aééééééé");
        assert_eq!(tail("abcdef", 2), "ef");
        assert_eq!(tail("abc", 8), "abc");
        assert_eq!(tail("abc", 0), "");
        assert_eq!(tail("🎮🎮🎮", 2), "🎮🎮");
    }
}
