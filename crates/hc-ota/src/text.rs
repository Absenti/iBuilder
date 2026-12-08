//! Découpage de texte sûr : un identifiant ou une empreinte vient d'un argument FFI ou d'un
//! fichier de `Documents` (`state.json`, un marqueur `.unknown/<id>`, un `refresh.txt`), donc
//! jamais d'un `&s[..n]` : l'indice 8 ou 12 peut tomber au milieu d'un caractère UTF-8 et faire
//! paniquer le processus au lieu de rendre un refus. La règle vit dans `hc_core::text` (une copie
//! pour tout le dépôt, testée là) ; ce module la garde sous son nom pour les appelants d'`hc-ota`.

pub use hc_core::text::{head, tail};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_are_formatted_without_a_panic() {
        // what trust::fingerprint_short builds, on a value that is not hex at all
        let h = "aaaaaaaééééééééééé";
        let got = format!("{}…{}", head(h, 8), tail(h, 8));
        assert_eq!(got, "aaaaaaaé…éééééééé");
    }
}
