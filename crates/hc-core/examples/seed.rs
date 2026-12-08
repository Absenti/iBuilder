//! Démonstration exécutable: `cargo run -p hc-core --example seed`.
//!
//! Fabrique un faux dossier de préparation (manifeste PSO + préparation shaders + un blob), le
//! packe en `seed.ibseed`, vérifie, dépaquette, compare octet à octet, puis casse un octet et
//! montre que `verify` refuse. Termine par un checkpoint relu et un `dry_run` de `close_all_fds`
//! (qui ne ferme rien: c'est une démonstration).

use std::error::Error;
use std::fs;

use hc_core::checkpoint::{CheckpointWriter, Progress, load_for};
use hc_core::dead10cc::close_all_fds;
use hc_core::seed::{pack_dir, unpack, verify};

fn main() -> Result<(), Box<dyn Error>> {
    let root = std::env::temp_dir().join(format!("hc-core-exemple-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;

    // ---- un faux dossier de seed -------------------------------------------------
    let src = root.join("faux-dossier");
    fs::create_dir_all(&src)?;
    fs::write(
        src.join("shaders-prep.json"),
        br#"{"variants":3,"features":["bindless","memoryless"],"warm":true}"#,
    )?;
    fs::write(
        src.join("pso_manifest.json"),
        br#"[{"pso":1,"hash":"f1e0f08cc43e21e3"},{"pso":2,"hash":"0badc0de"}]"#,
    )?;
    fs::write(
        src.join("blob.bin"),
        (0u8..=255).cycle().take(48 * 1024).collect::<Vec<u8>>(),
    )?;
    println!("dossier source   : {}", src.display());

    // ---- pack --------------------------------------------------------------------
    let seed = root.join("seed.ibseed");
    let packed = pack_dir(&src, &seed)?;
    println!(
        "pack             : {} ({} octets, {} blobs, {} octets de données)",
        seed.display(),
        fs::metadata(&seed)?.len(),
        packed.entries.len(),
        packed.total_bytes()
    );
    for e in &packed.entries {
        println!(
            "  - {:<22} {:>8} octets  crc32={:#010x}",
            e.name, e.size, e.crc
        );
    }
    println!(
        "manifeste        : {}",
        serde_json::to_string(&packed.manifest)?
    );

    // ---- verify ------------------------------------------------------------------
    let verified = verify(&seed)?;
    assert_eq!(verified, packed, "verify relit autre chose que pack");
    println!(
        "verify           : OK (en-tête, index et {} CRC32)",
        verified.entries.len()
    );

    // ---- unpack + comparaison ----------------------------------------------------
    let dest = root.join("depaquete");
    let un = unpack(&seed, &dest)?;
    assert_eq!(un, verified);
    let mut checked = 0;
    for e in &un.entries {
        let a = fs::read(src.join(&e.name))?;
        let b = fs::read(dest.join(&e.name))?;
        if a != b {
            return Err(format!("{} diffère après unpack", e.name).into());
        }
        checked += 1;
    }
    println!(
        "unpack           : OK ({} blobs identiques + {})",
        checked,
        dest.join("manifest.json").display()
    );

    // ---- un CRC cassé est refusé -------------------------------------------------
    let broken = root.join("seed-casse.ibseed");
    let mut bytes = fs::read(&seed)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&broken, &bytes)?;
    match verify(&broken) {
        Ok(_) => return Err("un seed au CRC cassé a été accepté".into()),
        Err(e) => println!("CRC cassé        : refusé ({e})"),
    }

    // ---- checkpoint ---------------------------------------------------------------
    let docs = root.join("Documents");
    let mut writer = CheckpointWriter::new(&docs, "0100ECD018EBE000")?;
    writer.force(
        &Progress::new(3, "shaders", 0.42, 1_234_567),
        hc_core::util::now_secs(),
    )?;
    let back = load_for(&docs, "0100ECD018EBE000", hc_core::util::now_secs())?;
    println!(
        "checkpoint       : {} (stage {}, fraction {:.2}, {} octets)",
        writer.path().display(),
        back.as_ref().map(|c| c.stage).unwrap_or(0),
        back.as_ref().map(|c| c.fraction).unwrap_or(0.0),
        back.as_ref().map(|c| c.bytes_written).unwrap_or(0)
    );

    // ---- anti-dead10cc, en dry_run ------------------------------------------------
    let report = close_all_fds(true)?;
    println!("close_all_fds    : {report} (dry_run, rien n'a été fermé)");

    let _ = fs::remove_dir_all(&root);
    println!("\nOK: pack -> verify -> unpack -> refus du CRC cassé");
    Ok(())
}
