//! `hc-ota-verify` — vérifie un pack avec la clé publique de son éditeur et, au besoin,
//! montre ou applique son installation.
//!
//! ```text
//! hc-ota-verify --pack <FICHIER.ibota> --pubkey <64 hex> [--sig <FICHIER.sig>] [--json]
//!               [--games-dir <DIR> [--dry-run | --install]]
//! ```
//!
//! Sortie 0 si et seulement si le pack est authentique et bien formé. Une altération d'un seul
//! octet (signature, manifeste, blob) sort 1 et le message nomme la vérification qui a échoué.

use std::path::PathBuf;
use std::process::ExitCode;

use hc_ota::hex::{hex_lower, unhex32};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(Usage(msg)) => {
            eprintln!("hc-ota-verify: {msg}");
            eprintln!(
                "usage: hc-ota-verify --pack <FICHIER.ibota> --pubkey <64 hex> [--sig <FICHIER>] [--json] \
                 [--games-dir <DIR> [--dry-run|--install]]"
            );
            ExitCode::from(2)
        }
        Err(Failure(msg)) => {
            eprintln!("hc-ota-verify: {msg}");
            ExitCode::FAILURE
        }
    }
}

enum CliError {
    Usage(String),
    Failure(String),
}

use CliError::{Failure, Usage};

fn run() -> Result<(), CliError> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "hc-ota-verify --pack <FICHIER.ibota> --pubkey <64 hex> [--sig <FICHIER>] [--json]\n\
             \x20             [--games-dir <DIR> [--dry-run | --install]]\n\n\
             Vérifie la signature Ed25519 du manifeste et l'intégrité de chaque profil.\n\
             --pubkey est la clé publique de l'éditeur (hc-ota-pack --print-pubkey)."
        );
        return Ok(());
    }
    let mut pack: Option<PathBuf> = None;
    let mut pubkey: Option<[u8; 32]> = None;
    let mut sig_file: Option<PathBuf> = None;
    let mut json = false;
    let mut games_dir: Option<PathBuf> = None;
    let mut install = false;
    let mut dry_run = false;

    let mut it = raw.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| -> Result<String, CliError> {
            it.next()
                .ok_or_else(|| Usage(format!("{name} attend une valeur")))
        };
        match arg.as_str() {
            "--pack" => pack = Some(PathBuf::from(value("--pack")?)),
            "--pubkey" => {
                let hex = value("--pubkey")?;
                pubkey = Some(unhex32(hex.trim()).ok_or_else(|| {
                    Usage("--pubkey doit être 32 octets en hexadécimal (64 caractères)".into())
                })?);
            }
            "--sig" => sig_file = Some(PathBuf::from(value("--sig")?)),
            "--json" => json = true,
            "--games-dir" => games_dir = Some(PathBuf::from(value("--games-dir")?)),
            "--install" => install = true,
            "--dry-run" => dry_run = true,
            other => return Err(Usage(format!("argument inconnu {other:?}"))),
        }
    }

    let pack = pack.ok_or_else(|| Usage("--pack <FICHIER.ibota> est requis".into()))?;
    if install && dry_run {
        return Err(Usage("--install et --dry-run s'excluent".into()));
    }
    if (install || dry_run) && games_dir.is_none() {
        return Err(Usage(
            "--install/--dry-run demandent --games-dir <DIR>".into(),
        ));
    }

    let key = pubkey.ok_or_else(|| {
        Usage("--pubkey <64 hex> est requis (la clé publique de l'éditeur)".into())
    })?;

    // La signature détachée, si fournie, doit être celle du pack (le pack reste la référence).
    let bytes =
        std::fs::read(&pack).map_err(|e| Failure(format!("lecture de {}: {e}", pack.display())))?;
    if let Some(sig_path) = &sig_file {
        let external = std::fs::read(sig_path)
            .map_err(|e| Failure(format!("lecture de {}: {e}", sig_path.display())))?;
        let embedded = hc_ota::embedded_signature(&bytes)
            .map_err(|e| Failure(format!("{}: {e}", pack.display())))?;
        if external.len() != 64 || external != embedded {
            return Err(Failure(format!(
                "{}: signature détachée différente de celle du pack",
                sig_path.display()
            )));
        }
    }

    let manifest = hc_ota::verify_bytes(&bytes, &key)
        .map_err(|e| Failure(format!("{}: {e}", pack.display())))?;

    if json {
        let s = serde_json::to_string_pretty(&manifest)
            .map_err(|e| Failure(format!("manifeste: {e}")))?;
        println!("{s}");
    } else {
        println!(
            "OK  {}  {} octets  titre {:?}  v{}  {} profil(s)  clé {}",
            pack.display(),
            bytes.len(),
            manifest.title,
            manifest.version,
            manifest.profiles.len(),
            hex_lower(&key)
        );
        for p in &manifest.profiles {
            println!(
                "  {}  v{} ({})  {} octets  sha256 {}",
                p.path, p.version, p.display_version, p.size, p.sha256
            );
        }
    }

    if let Some(dir) = games_dir {
        let report = hc_ota::install(&manifest, &dir, !install)
            .map_err(|e| Failure(format!("installation dans {}: {e}", dir.display())))?;
        for line in report.lines() {
            println!("{line}");
        }
        if report.dry_run {
            println!(
                "dry-run: {} à écrire, {} inchangé(s), {} refusé(s) — rien n'a été modifié",
                report.count(hc_ota::Action::Create) + report.count(hc_ota::Action::Replace),
                report.count(hc_ota::Action::Unchanged),
                report.count(hc_ota::Action::Refused)
            );
        } else {
            println!(
                "installé: {} fichier(s) écrit(s) dans {}",
                report.written(),
                dir.display()
            );
        }
    }
    Ok(())
}
