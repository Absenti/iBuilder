//! `ibuilder-reader`: écrit, essaie et emballe des lecteurs de formats (`docs/OTA-READERS.md`). Outil de Mac, jamais dans l'app.
//!
//! ```text
//! ibuilder-reader check   <a.ibr>...
//! ibuilder-reader try     <a.ibr> <fichier>
//! ibuilder-reader unknown <RomFS.img | dossier> [--dlc <image>]...
//! ibuilder-reader pack    --key-env <VAR> --version <N> [--title <T>] [--created AAAA-MM-JJ] --out <x.ibreaders> <a.ibr>...
//! ibuilder-reader verify  <x.ibreaders> [--trusted <empreinte ed25519:… | clé 64 hex>] [--texts <dossier>]
//! ```
//!
//! La graine privée ne se donne que par `--key-env <VAR>`, comme pour `hc-ota-host`, dont `genkey` et `fingerprint` servent ici aussi: une clé d'éditeur signe des moteurs et des lecteurs.

use hc_ota::hex::unhex32;
use hc_ota::host::{fingerprint, parse_fingerprint};
use ibuilder_readers::Reader;
use ibuilder_shadersplit::readers::{game_files, recognises, try_file, unknown_containers};
use ibuilder_shadersplit::source::{FileSource, Source};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "ibuilder-reader check <a.ibr>...
ibuilder-reader try <a.ibr> <fichier>
ibuilder-reader unknown <RomFS.img | dossier> [--dlc <image>]...
ibuilder-reader pack --key-env <VAR> --version <N> [--title <T>] [--created AAAA-MM-JJ] --out <x.ibreaders> <a.ibr>...
ibuilder-reader verify <x.ibreaders> [--trusted <empreinte | clé>] [--texts <dossier>]
voir docs/OTA-READERS.md";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ibuilder-reader : {e}");
            ExitCode::FAILURE
        }
    }
}

type Args<'a> = (Vec<(&'a str, &'a str)>, Vec<&'a str>);

/// The options (`--name value`) and the rest, in order
fn split_args(args: &[String]) -> Result<Args<'_>, String> {
    let (mut opts, mut rest) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.strip_prefix("--") {
            Some(name) => {
                let v = it.next().ok_or(format!("--{name} : il manque sa valeur"))?;
                opts.push((name, v.as_str()));
            }
            None => rest.push(a.as_str()),
        }
    }
    Ok((opts, rest))
}

fn read(path: &str) -> Result<Reader, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path} : {e}"))?;
    Reader::parse(&text).map_err(|e| format!("{path} : {e}"))
}

fn describe(r: &Reader) -> String {
    format!(
        "{} r{}  « {} »  {}{}",
        r.name(),
        r.revision(),
        r.title(),
        r.digest(),
        if r.parallel() { "  parallèle" } else { "" }
    )
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((cmd, args)) = args.split_first() else {
        return Err(USAGE.into());
    };
    let (opts, rest) = split_args(args)?;
    let known: &[&str] = match cmd.as_str() {
        "unknown" => &["dlc"],
        "pack" => &["key-env", "version", "title", "created", "out"],
        "verify" => &["trusted", "texts"],
        _ => &[],
    };
    if let Some((o, _)) = opts.iter().find(|(o, _)| !known.contains(o)) {
        return Err(format!("option --{o} inconnue\n{USAGE}"));
    }
    let opt = |name: &str| opts.iter().find(|(o, _)| *o == name).map(|(_, v)| *v);
    match (cmd.as_str(), rest.as_slice()) {
        ("check", files @ [_, ..]) => {
            for f in files {
                println!("{f} : {}", describe(&read(f)?));
            }
            Ok(())
        }
        ("try", [reader, file]) => try_one(&read(reader)?, Path::new(file)),
        ("unknown", [romfs]) => {
            let dlc: Vec<&Path> = opts.iter().map(|(_, v)| Path::new(*v)).collect();
            let lines = unknown_containers(&game_files(Path::new(romfs), &dlc)?, 100);
            println!(
                "{} sorte(s) de fichiers qu'aucun lecteur intégré ne reconnaît, la plus grosse d'abord :",
                lines.len()
            );
            for l in lines {
                println!("  {l}");
            }
            Ok(())
        }
        ("pack", files @ [_, ..]) => {
            let need = |n: &str| opt(n).ok_or(format!("--{n} est requis\n{USAGE}"));
            let var = need("key-env")?;
            let seed = std::env::var(var)
                .ok()
                .and_then(|s| unhex32(s.trim()))
                .ok_or(format!("la variable {var} doit contenir la graine (64 hexadécimaux ; `hc-ota-host genkey` en fait une)"))?;
            let version = need("version")?;
            let version = version
                .parse()
                .map_err(|_| format!("--version {version} n'est pas un entier"))?;
            let created = match opt("created") {
                Some(d) => d.to_string(),
                None => today()?,
            };
            let texts = files
                .iter()
                .map(|f| Ok(read(f)?.text().to_string()))
                .collect::<Result<Vec<_>, String>>()?;
            let out = need("out")?;
            let title = opt("title").unwrap_or("Lecteurs de formats");
            let bytes = hc_ota::readers::assemble(title, version, &created, texts, &seed)
                .map_err(|e| e.to_string())?;
            hc_ota::install::write_atomic(Path::new(out), &bytes).map_err(|e| e.to_string())?;
            show(Path::new(out)).map(|_| ())
        }
        ("verify", [file]) => {
            let p = show(Path::new(file))?;
            if let Some(t) = opt("trusted") {
                let want = parse_fingerprint(t)
                    .or_else(|| unhex32(t).map(|k| fingerprint(&k)))
                    .ok_or("--trusted : une empreinte entière (ed25519:…) ou une clé publique")?;
                if want != p.publisher {
                    return Err(format!("ce pack n'est pas signé par {want}"));
                }
                println!("éditeur attendu : oui");
            }
            if let Some(dir) = opt("texts") {
                std::fs::create_dir_all(dir).map_err(|e| format!("{dir} : {e}"))?;
                for r in &p.readers {
                    let f = Path::new(dir).join(format!("{}.ibr", r.name()));
                    std::fs::write(&f, r.text()).map_err(|e| format!("{} : {e}", f.display()))?;
                }
                println!("textes des lecteurs écrits dans {dir}");
            }
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn show(pack: &Path) -> Result<hc_ota::readers::ReadersPack, String> {
    let p = hc_ota::readers::verify(pack).map_err(|e| format!("{} : {e}", pack.display()))?;
    println!(
        "{} : « {} » version {} ({}), {} lecteur(s)",
        pack.display(),
        p.title,
        p.version,
        p.created,
        p.readers.len()
    );
    println!("éditeur  {}", p.publisher);
    for r in &p.readers {
        println!("  {}", describe(r));
    }
    Ok(p)
}

fn try_one(r: &Reader, file: &Path) -> Result<(), String> {
    let open = |p: &Path| FileSource::open(p).map_err(|e| format!("{} : {e}", p.display()));
    let src = open(file)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    if !recognises(r, &name, &src) {
        return Err(format!(
            "aucune ligne `match` de « {} » ne reconnaît ce fichier",
            r.name()
        ));
    }
    let beside: Vec<(String, FileSource)> = r
        .beside(&name)
        .into_iter()
        .map(|b| Ok((b.clone(), open(&file.with_file_name(&b))?)))
        .collect::<Result<_, String>>()?;
    let beside: Vec<(String, &dyn Source)> = beside
        .iter()
        .map(|(n, s)| (n.clone(), s as &dyn Source))
        .collect();
    let t = std::time::Instant::now();
    let found = try_file(r, &name, &src, &beside, &|l| println!("  {l}"))?;
    let Some(found) = found else {
        println!("« {} » dit que ce fichier n'est pas à lui (skip)", r.name());
        return Ok(());
    };
    let mut stages: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &found {
        *stages.entry(s.st.short()).or_default() += 1;
    }
    let stages: Vec<String> = stages.iter().map(|(s, n)| format!("{n} {s}")).collect();
    println!(
        "{} shader(s) trouvé(s) en {:.2} s ({} Mo lus) : {}",
        found.len(),
        t.elapsed().as_secs_f64(),
        src.len() >> 20,
        stages.join(", ")
    );
    for s in found.iter().take(10) {
        println!("  {}  {} octets de code", s.label, s.code.len());
    }
    if found.len() > 10 {
        println!("  ...");
    }
    Ok(())
}

/// `AAAA-MM-JJ`: the clock enters here, not in the library
fn today() -> Result<String, String> {
    let o = std::process::Command::new("/bin/date")
        .args(["-u", "+%F"])
        .output()
        .map_err(|e| format!("date : {e}"))?;
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_a_text_to_a_signed_pack() {
        let dir = std::env::temp_dir().join(format!("ibuilder-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let go = |a: &[&str]| run(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let ibr = p("one.ibr");
        std::fs::write(
            &ibr,
            "ibr 1\nreader one 2 \"One\"\nmatch magic 0 \"ONE!\"\nscan file[4..] as \"all\"\n",
        )
        .unwrap();
        std::fs::write(p("bad.ibr"), "ibr 1\nreader bad 1 \"Bad\"\n").unwrap();
        std::fs::write(p("a.one"), b"ONE! nothing in it").unwrap();
        std::fs::write(p("a.two"), b"TWO! nothing in it").unwrap();
        go(&["check", &ibr]).unwrap();
        assert!(
            go(&["check", &ibr, &p("bad.ibr")])
                .unwrap_err()
                .contains("bad.ibr")
        );
        go(&["try", &ibr, &p("a.one")]).unwrap();
        assert!(
            go(&["try", &ibr, &p("a.two")])
                .unwrap_err()
                .contains("match")
        );
        go(&["unknown", &p("")]).unwrap();

        let out = p("x.ibreaders");
        let pack = |var: &str| {
            go(&[
                "pack",
                "--key-env",
                var,
                "--version",
                "3",
                "--out",
                &out,
                &ibr,
            ])
        };
        assert!(pack("IBUILDER_READER_NO_SEED").is_err() && !Path::new(&out).exists());
        // SAFETY: a throwaway seed, set by the only test of this process
        unsafe { std::env::set_var("IBUILDER_READER_TEST_SEED", "11".repeat(32)) };
        pack("IBUILDER_READER_TEST_SEED").unwrap();
        let fp = fingerprint(&hc_ota::public_key(&[0x11; 32]));
        go(&["verify", &out, "--trusted", &fp, "--texts", &p("texts")]).unwrap();
        assert!(go(&["verify", &out, "--trusted", &"00".repeat(32)]).is_err());
        assert_eq!(
            std::fs::read(p("texts/one.ibr")).unwrap(),
            std::fs::read(&ibr).unwrap()
        );
        assert!(
            go(&["pack", "--key", "x", &ibr])
                .unwrap_err()
                .contains("--key inconnue")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
