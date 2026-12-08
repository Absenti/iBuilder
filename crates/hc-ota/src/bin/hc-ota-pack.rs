//! `hc-ota-pack` — produit un `.ibota` signé et sa signature détachée.
//!
//! ```text
//! hc-ota-pack --profiles <DIR> --key <hex-32-octets> --version <N> --out <pack.ibota>
//!             [--title <TITRE>] [--print-pubkey]
//! ```
//!
//! `<DIR>` est un dossier de profils (`<TitleID>/game.tsv`, comme `Documents/games`) ou un
//! `game.tsv` unique à sa racine. La clé privée est une graine Ed25519 de 32 octets en
//! hexadécimal; elle n'est lue que depuis la ligne de commande (ou `--key-env <VAR>`), jamais
//! écrite dans le pack. `--print-pubkey` affiche la clé publique dérivée (celle que l'utilisateur
//! ajoute à ses éditeurs de confiance, et que `hc-ota-verify --pubkey` attend) sans rien produire.

use std::path::PathBuf;
use std::process::ExitCode;

use hc_ota::hex::{hex_lower, unhex32};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(Usage(msg)) => {
            eprintln!("hc-ota-pack: {msg}");
            eprintln!(
                "usage: hc-ota-pack --profiles <DIR> --key <64 hex> --version <N> --out <FICHIER.ibota> [--title <TITRE>] [--print-pubkey]"
            );
            ExitCode::from(2)
        }
        Err(Failure(msg)) => {
            eprintln!("hc-ota-pack: {msg}");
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
            "hc-ota-pack --profiles <DIR> --key <64 hex> --version <N> --out <FICHIER.ibota>\n\
             \x20           [--title <TITRE>] [--print-pubkey] [--key-env <VAR>]\n\n\
             Produit un pack de profils signé (IBOTA001) et sa signature détachée <out>.sig.\n\
             --print-pubkey affiche la clé publique de --key et s'arrête."
        );
        return Ok(());
    }
    let mut profiles: Option<PathBuf> = None;
    let mut key_hex: Option<String> = None;
    let mut version: Option<u32> = None;
    let mut out: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    let mut print_pubkey = false;

    let mut it = raw.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| -> Result<String, CliError> {
            it.next()
                .ok_or_else(|| Usage(format!("{name} attend une valeur")))
        };
        match arg.as_str() {
            "--profiles" => profiles = Some(PathBuf::from(value("--profiles")?)),
            "--key" => key_hex = Some(value("--key")?),
            "--key-env" => {
                let var = value("--key-env")?;
                key_hex =
                    Some(std::env::var(&var).map_err(|_| {
                        Usage(format!("variable {var} absente de l'environnement"))
                    })?);
            }
            "--version" => {
                let v = value("--version")?;
                version = Some(
                    v.parse()
                        .map_err(|_| Usage(format!("--version {v:?} n'est pas un entier")))?,
                );
            }
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--title" => title = Some(value("--title")?),
            "--print-pubkey" => print_pubkey = true,
            other => return Err(Usage(format!("argument inconnu {other:?}"))),
        }
    }

    let key_hex = key_hex.ok_or_else(|| Usage("--key <64 hex> est requis".into()))?;
    let seed = unhex32(key_hex.trim())
        .ok_or_else(|| Usage("--key doit être 32 octets en hexadécimal (64 caractères)".into()))?;

    if print_pubkey {
        println!("{}", hex_lower(&hc_ota::public_key(&seed)));
        if out.is_none() && profiles.is_none() {
            return Ok(());
        }
    }

    let profiles = profiles.ok_or_else(|| Usage("--profiles <DIR> est requis".into()))?;
    let version = version.ok_or_else(|| Usage("--version <N> est requis".into()))?;
    let out = out.ok_or_else(|| Usage("--out <FICHIER.ibota> est requis".into()))?;

    let manifest = hc_ota::manifest_from_dir(&profiles, title.as_deref(), version)
        .map_err(|e| Failure(e.to_string()))?;
    let written = hc_ota::write_pack(&out, &manifest, &seed).map_err(|e| Failure(e.to_string()))?;

    println!(
        "pack  {}  {} octets  titre {:?}  v{}  {} profil(s)",
        written.path.display(),
        written.bytes,
        manifest.title,
        manifest.version,
        manifest.profiles.len()
    );
    println!(
        "sig   {}  {}",
        written.sig_path.display(),
        hex_lower(&written.signature)
    );
    println!("clé publique  {}", hex_lower(&hc_ota::public_key(&seed)));
    for p in &manifest.profiles {
        println!(
            "  {}  v{}  {} octets  sha256 {}",
            p.path, p.version, p.size, p.sha256
        );
    }
    Ok(())
}
