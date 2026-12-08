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
