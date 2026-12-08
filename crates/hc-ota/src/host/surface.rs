//! Ce que l'app demande au moteur, confronté à ce qu'un moteur précis exporte vraiment.
//!
//! Le contrat est `contracts/host-surface.tsv` (vérifié contre le dépôt par `scripts/gate-host-surface.sh`), embarqué ici à la
//! compilation : l'app n'a pas besoin du fichier. [`report`] prend les exports d'une dylib (lus par [`super::macho::inspect`], sans
//! `dlopen`, donc avant même de lancer un jeu) et rend, symbole par symbole, s'il est exporté.
//!
//! « Exporté » ne veut pas dire « marche » : un moteur peut exporter un symbole dont le corps ne fait rien (`dm_opmode` est un
//! `return 1` dans un des patchs). Le rapport ne dit donc que ce qu'il sait : présent ou absent dans l'arbre d'exports.

use std::collections::BTreeSet;

/// Le contrat, tel que le dépôt le vérifie.
pub const CONTRACT_TSV: &str = include_str!("../../../../contracts/host-surface.tsv");

/// Une ligne du contrat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractRow {
    pub symbol: String,
    /// réglable pendant une partie (`live=yes`)
    pub live: bool,
    /// à quoi il sert, en une ligne (français)
    pub note: String,
}

/// Une ligne du rapport : le contrat, plus la présence dans le moteur examiné.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceRow {
    pub symbol: String,
    pub live: bool,
    pub exported: bool,
    pub note: String,
}

/// Les lignes du contrat (commentaires et lignes incomplètes ignorés).
pub fn contract() -> Vec<ContractRow> {
    parse_contract(CONTRACT_TSV)
}

pub fn parse_contract(text: &str) -> Vec<ContractRow> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            // symbol kind requested_by verified_by from_patch live note
            if c.len() < 7 || c[0].is_empty() {
                return None;
            }
            Some(ContractRow {
                symbol: c[0].to_string(),
                live: c[5] == "yes",
                note: c[6].to_string(),
            })
        })
        .collect()
}

/// Le contrat confronté aux exports d'un moteur (noms sans le `_` de tête, comme [`super::HostImage::exports`]).
pub fn report(exports: &BTreeSet<String>) -> Vec<SurfaceRow> {
    contract()
        .into_iter()
        .map(|r| SurfaceRow {
            exported: exports.contains(&r.symbol),
            symbol: r.symbol,
            live: r.live,
            note: r.note,
        })
        .collect()
}

/// Le rapport en TSV, une ligne par symbole : `symbol TAB live(0/1) TAB exported(0/1) TAB note LF`.
pub fn report_tsv(rows: &[SurfaceRow]) -> String {
    let mut out = String::new();
    for r in rows {
        let note: String = r
            .note
            .chars()
            .map(|c| {
                if matches!(c, '\t' | '\n' | '\r') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            r.symbol, r.live as u8, r.exported as u8, note
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_contract_is_the_repository_s_and_parses_whole() {
        let rows = contract();
        // the gate (scripts/gate-host-surface.sh) checks the file against the repository; here: every data line is read
        let data_lines = CONTRACT_TSV
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .count();
        assert_eq!(rows.len(), data_lines);
        assert!(rows.len() >= 30, "{}", rows.len());
        let fit = rows
            .iter()
            .find(|r| r.symbol == "dm_front_set_picture_fit")
            .expect("the picture fit is in the contract");
        assert!(fit.live);
        assert!(
            rows.iter()
                .any(|r| r.symbol == "dm_front_set_layer" && !r.live)
        );
        let mut names: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), rows.len(), "a symbol twice in the contract");
    }

    #[test]
    fn the_report_says_exported_or_not_and_nothing_else() {
        let exports: BTreeSet<String> = [
            "dm_front_set_layer",
            "mtl_low_latency_set",
            "not_in_contract",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let rows = report(&exports);
        assert_eq!(
            rows.len(),
            contract().len(),
            "one row per contract symbol, none added"
        );
        let by = |s: &str| rows.iter().find(|r| r.symbol == s).unwrap().clone();
        assert!(by("dm_front_set_layer").exported);
        assert!(by("mtl_low_latency_set").exported && by("mtl_low_latency_set").live);
        assert!(!by("dm_front_set_picture_fit").exported);
        let tsv = report_tsv(&rows);
        assert!(tsv.contains("mtl_low_latency_set\t1\t1\t"), "{tsv}");
        assert!(tsv.contains("dm_front_set_picture_fit\t1\t0\t"));
        assert!(!tsv.contains("not_in_contract"));
        assert_eq!(tsv.lines().count(), rows.len());
        assert!(tsv.lines().all(|l| l.split('\t').count() == 4));
    }

    #[test]
    fn a_broken_line_is_skipped_not_misread() {
        let rows = parse_contract("# c\nonly\tthree\tcols\n\nsym\tfn\ta\tb\tc\tyes\tnote\n");
        assert_eq!(
            rows,
            vec![ContractRow {
                symbol: "sym".into(),
                live: true,
                note: "note".into()
            }]
        );
    }
}
