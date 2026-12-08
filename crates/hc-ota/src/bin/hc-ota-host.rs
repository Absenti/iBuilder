//! `hc-ota-host` — produit et vérifie les packs moteur `.ibhost` (IBHOST02, qui portent la clé de leur éditeur). Voir `docs/HOST-OTA.md`.
//!
//! ```text
//! hc-ota-host genkey
//! hc-ota-host fingerprint <clé publique, 64 hex>
//! hc-ota-host inspect --host <dylib> [--platform ios|sim]
//! hc-ota-host pack    --host <dylib> --key-env <VAR> --version <N> --title <T> --engine-base <B> --engine-series <S>
//!                     --engine-label <L> --out <x.ibhost> [--created YYYY-MM-DD] [--min-build N] [--max-build N]
//!                     [--app-abi N] [--hyper-abi N] [--allow-incomplete]
//! hc-ota-host verify  --pack <x.ibhost> [--trusted <clé 64 hex | empreinte ed25519:…>] [--chain <12 hex> --build <N> --platform ios|sim]
//! ```
//!
//! La **graine privée** ne se donne que par `--key-env <VAR>` (jamais en argument: l'historique du shell et `ps` la verraient) et
//! n'est écrite nulle part. `genkey` lit 32 octets dans `/dev/urandom`, affiche la graine et la clé publique, et ne garde rien: à
//! l'opérateur de ranger la graine hors du dépôt et de transmettre la clé publique (ou son empreinte) aux utilisateurs qui voudront lui faire
//! confiance: l'app n'épingle aucune clé, chacun choisit ses éditeurs (`docs/HOST-OTA.md`).
//!
//! La chaîne de shaders, la plateforme et les symboles exportés sont **lus dans la dylib**, pas saisis.

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use hc_ota::hex::{hex_lower, unhex32};
use hc_ota::host::manifest::{AbiInfo, AppRange, EngineInfo, FORMAT, HOST_FILE, HostFile};
use hc_ota::host::{
    APP_ABI, AppContract, HYPER_ABI, HostManifest, Platform, check_pack, fingerprint,
    fingerprint_groups, fingerprint_short, inspect, pack, parse_fingerprint,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((2, m)) => {
            eprintln!(
                "hc-ota-host: {m}\nusage: hc-ota-host genkey | inspect | pack | verify   (--help)"
            );
            ExitCode::from(2)
        }
        Err((_, m)) => {
            eprintln!("hc-ota-host: {m}");
            ExitCode::FAILURE
        }
    }
}

type R<T> = Result<T, (u8, String)>;

fn usage<T>(m: impl Into<String>) -> R<T> {
    Err((2, m.into()))
}
fn fail<T>(m: impl Into<String>) -> R<T> {
    Err((1, m.into()))
}

struct Args(Vec<String>);

impl Args {
    fn get(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .position(|a| a == name)
            .and_then(|i| self.0.get(i + 1).cloned())
    }
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    fn need(&self, name: &str) -> R<String> {
        self.get(name)
            .map_or_else(|| usage(format!("{name} est requis")), Ok)
    }
    fn num<T: std::str::FromStr>(&self, name: &str, default: T) -> R<T> {
        match self.get(name) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .or_else(|_| usage(format!("{name} {v:?} n'est pas un entier"))),
        }
    }
}

fn run() -> R<()> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = raw.first().cloned() else {
        return usage("une commande est requise");
    };
    if cmd == "-h" || cmd == "--help" {
        println!(
            "hc-ota-host genkey | fingerprint HEX | inspect --host F | pack --host F --key-env VAR --version N ... --out X.ibhost | verify --pack X [--trusted KEY|FP]\nvoir docs/HOST-OTA.md"
        );
        return Ok(());
    }
    let a = Args(raw[1..].to_vec());
    match cmd.as_str() {
        "genkey" => {
            let mut seed = [0u8; 32];
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut seed))
                .map_err(|e| (1, format!("/dev/urandom : {e}")))?;
            println!("graine (SECRÈTE, hors du dépôt)  {}", hex_lower(&seed));
            let key = hc_ota::public_key(&seed);
            println!("clé publique (à donner)          {}", hex_lower(&key));
            println!("empreinte                        {}", fingerprint(&key));
            Ok(())
        }
        "fingerprint" => {
            let Some(arg) = a.0.first() else {
                return usage("hc-ota-host fingerprint <clé publique, 64 hexadécimaux>");
            };
            let key = unhex32(arg.trim()).ok_or((
                2,
                "la clé publique doit être 32 octets en hexadécimal (64 caractères)".to_string(),
            ))?;
            if !hc_ota::ed25519::is_valid_public_key(&key) {
                return fail(
                    "ce n'est pas une clé publique Ed25519 valable (point invalide ou d'ordre faible)",
                );
            }
            let fp = fingerprint(&key);
            println!("{fp}");
            println!("court   {}", fingerprint_short(&fp));
            println!("groupes {}", fingerprint_groups(&fp));
            Ok(())
        }
        "inspect" => {
            let host = PathBuf::from(a.need("--host")?);
            let bytes =
                std::fs::read(&host).map_err(|e| (1, format!("{} : {e}", host.display())))?;
            let img = inspect(&bytes).map_err(|e| (1, e))?;
            println!("dylib      {}  {} octets", host.display(), img.size);
            println!(
                "plateforme {} ({})",
                img.platform_name().unwrap_or("inconnue"),
                img.platform
            );
            println!("chaîne     {}", img.chain.as_deref().unwrap_or("(aucune)"));
            println!("signée     {}", if img.signed { "oui" } else { "non" });
            println!("exports    {}", img.exports.len());
            let plat = match a.get("--platform").as_deref() {
                Some(p) => Platform::parse(p).ok_or((2, "--platform ios|sim".to_string()))?,
                None => {
                    if img.platform_name() == Some("sim") {
                        Platform::Simulator
                    } else {
                        Platform::Ios
                    }
                }
            };
            let c = AppContract::new("000000000000", 0, plat);
            let missing: Vec<&String> = c
                .required
                .iter()
                .filter(|r| !img.exports.contains(*r))
                .collect();
            if missing.is_empty() {
                println!("symboles de l'app ({}) : tous exportés", c.required.len());
            } else {
                println!(
                    "symboles de l'app manquants : {}",
                    missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(())
        }
        "pack" => {
            let host = PathBuf::from(a.need("--host")?);
            let out = PathBuf::from(a.need("--out")?);
            let var = a.need("--key-env")?;
            let key_hex = std::env::var(&var)
                .map_err(|_| (2, format!("variable {var} absente de l'environnement")))?;
            let seed = unhex32(key_hex.trim()).ok_or((
                2,
                "la graine doit être 32 octets en hexadécimal".to_string(),
            ))?;
            let bytes =
                std::fs::read(&host).map_err(|e| (1, format!("{} : {e}", host.display())))?;
            let img = inspect(&bytes).map_err(|e| (1, e))?;
            let platform = img
                .platform_name()
                .ok_or_else(|| (1, format!("plateforme Mach-O {} inconnue", img.platform)))?;
            let chain = img.chain.clone().ok_or((
                1,
                "aucune chaîne de shaders (jeton de 12 hexadécimaux) dans la dylib".to_string(),
            ))?;
            let plat = Platform::parse(platform).ok_or((1, "plateforme".to_string()))?;
            let contract = AppContract::new(chain.clone(), 0, plat);
            let missing: Vec<&String> = contract
                .required
                .iter()
                .filter(|r| !img.exports.contains(*r))
                .collect();
            if !missing.is_empty() && !a.has("--allow-incomplete") {
                return fail(format!(
                    "la dylib n'exporte pas {} : refus de produire un pack que l'app refuserait (--allow-incomplete pour un essai)",
                    missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let symbols: Vec<String> = contract
                .required
                .iter()
                .filter(|r| img.exports.contains(*r))
                .cloned()
                .collect();
            let m = HostManifest {
                format: FORMAT.into(),
                title: a.need("--title")?,
                version: a.num("--version", 0u32)?,
                created: a.get("--created").unwrap_or_else(today),
                platform: platform.into(),
                engine: EngineInfo {
                    base: a.need("--engine-base")?,
                    series: a.need("--engine-series")?,
                    label: a.need("--engine-label")?,
                },
                host: HostFile {
                    file: HOST_FILE.into(),
                    size: bytes.len() as u64,
                    sha256: hex_lower(&hc_ota::sha256(&bytes)),
                },
                chain,
                abi: AbiInfo {
                    app_abi: a.num("--app-abi", APP_ABI)?,
                    hyper_abi: a.num("--hyper-abi", HYPER_ABI)?,
                    symbols,
                },
                app: AppRange {
                    min_build: a.num("--min-build", 0u64)?,
                    max_build: a.num("--max-build", 0u64)?,
                },
            };
            let n = pack::write_pack(&out, &m, &bytes, &seed).map_err(|e| (1, e.to_string()))?;
            println!("pack  {}  {} octets", out.display(), n);
            println!(
                "      « {} » r{}  {}  chaîne {}  sha256 {}",
                m.title, m.version, m.platform, m.chain, m.host.sha256
            );
            let key = hc_ota::public_key(&seed);
            println!("éditeur (clé portée par le pack)  {}", hex_lower(&key));
            println!("empreinte                         {}", fingerprint(&key));
            Ok(())
        }
        "verify" => {
            let p = PathBuf::from(a.need("--pack")?);
            let v = pack::verify(&p).map_err(|e| (1, e.to_string()))?;
            let m = &v.manifest;
            let fp = fingerprint(&v.publisher);
            println!(
                "signature valide par la clé que le pack porte ; « {} » r{} ({})  {}  chaîne {}  sha256 {}",
                m.title, m.version, m.created, m.platform, m.chain, m.host.sha256
            );
            println!("éditeur  {}  ({})", fp, hex_lower(&v.publisher));
            if let Some(t) = a.get("--trusted") {
                let want = match parse_fingerprint(&t) {
                    Some(f) => f,
                    None => fingerprint(&unhex32(t.trim()).ok_or((2, "--trusted: une clé (64 hexadécimaux) ou une empreinte entière (ed25519:…)".to_string()))?),
                };
                if want != fp {
                    return fail(format!(
                        "l'éditeur de ce pack ({fp}) n'est pas celui attendu ({want}) : ne lui fais pas confiance"
                    ));
                }
                println!("éditeur attendu : oui");
            } else {
                println!(
                    "(la signature prouve l'éditeur, pas sa fiabilité : compare cette empreinte à celle que l'éditeur t'a donnée, ou passe --trusted)"
                );
            }
            let img = inspect(&v.host).map_err(|e| (1, e))?;
            if let Some(chain) = a.get("--chain") {
                let plat =
                    Platform::parse(&a.get("--platform").unwrap_or_else(|| m.platform.clone()))
                        .ok_or((2, "--platform ios|sim".to_string()))?;
                let c = AppContract::new(chain, a.num("--build", 0u64)?, plat);
                match check_pack(m, &img, &c) {
                    Ok(_) => println!("passerelle : compatible avec l'app décrite"),
                    Err(g) => return fail(format!("passerelle : {g}")),
                }
            }
            Ok(())
        }
        other => usage(format!("commande inconnue {other:?}")),
    }
}

/// `YYYY-MM-DD` (UTC) depuis l'horloge du poste de production: le seul endroit où le temps entre, et pas dans la bibliothèque.
fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
