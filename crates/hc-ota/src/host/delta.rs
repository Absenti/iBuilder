//! Mises à jour du moteur par **différence**, sans changer la règle de confiance.
//!
//! Un moteur hôte pèse ~200 Mo ; le remplacer en entier à chaque révision coûte cher en 4G. Un
//! `IBDELTA1` ne transporte que les différences, et **la signature reste celle du résultat** : le
//! patch ne porte aucune autorité, il produit des octets dont le SHA-256 et la taille doivent être
//! ceux de l'entrée signée du manifeste (`host::pack`). Un patch hostile ne peut donc pas faire
//! installer autre chose que la cible signée — au pire il échoue.
//!
//! Ce que le format refuse, avant toute allocation qui dépend de lui :
//!
//! * une taille de sortie annoncée au-dessus du plafond ([`MAX_OUT`]) ;
//! * un nombre d'opérations au-dessus de [`MAX_OPS`] ;
//! * une copie hors des octets de base, ou qui dépasse la sortie annoncée ;
//! * un littéral plus long que [`MAX_LIT`] ou que la sortie annoncée ;
//! * un patch tronqué (chaque lecture est bornée) ;
//! * un résultat dont le SHA-256 n'est pas celui annoncé.
//!
//! Une boucle est impossible par construction : `COPY` ne lit que dans la **base**, jamais dans la
//! sortie en cours, donc aucun octet produit ne peut être réinjecté. Il n'y a ni saut, ni
//! récursion, ni adresse calculée : une passe linéaire d'opérations.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};
use crate::manifest::sha256;

/// Magie du patch.
pub const MAGIC: &[u8; 8] = b"IBDELTA1";
/// Taille maximale d'un moteur reconstruit (un dylib hôte réel fait ~200 Mo).
pub const MAX_OUT: u64 = 512 << 20;
/// Nombre maximal d'opérations.
pub const MAX_OPS: u32 = 1 << 20;
/// Longueur maximale d'un littéral, bornée pour ne pas lire des Go d'un coup.
pub const MAX_LIT: u32 = 4 << 20;
/// Taille de bloc du diff.
pub const BLOCK: usize = 16 << 10;

const OP_COPY: u8 = 1;
const OP_LIT: u8 = 2;
const HEADER: usize = 8 + 8 + 32 + 4;

/// Un patch vérifié, prêt à produire les octets de la cible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    pub out_len: u64,
    pub out_sha: [u8; 32],
    pub ops: u32,
}

/// Octets d'une opération hors littéral : `COPY` = 1 + 8 + 8.
const OP_MAX_FIXED: u64 = 17;

/// Compteur des temporaires de ce processus : deux reconstructions concurrentes vers la même
/// sortie n'écrivent jamais dans le même fichier.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn take<'a>(p: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = at
        .checked_add(n)
        .ok_or_else(|| Error::bad("IBDELTA1: offset overflow"))?;
    let s = p
        .get(*at..end)
        .ok_or_else(|| Error::bad("IBDELTA1: patch tronqué"))?;
    *at = end;
    Ok(s)
}

fn u32_at(p: &[u8], at: &mut usize) -> Result<u32> {
    let b = take(p, at, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(p: &[u8], at: &mut usize) -> Result<u64> {
    let b = take(p, at, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Lit exactement `N` octets du patch ; une fin prématurée est un patch tronqué.
fn read_n<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut b = [0u8; N];
    read_into(r, &mut b)?;
    Ok(b)
}

fn read_into(r: &mut impl Read, b: &mut [u8]) -> Result<()> {
    r.read_exact(b).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::bad("IBDELTA1: patch tronqué")
        } else {
            Error::bad(format!("IBDELTA1: lecture du patch : {e}"))
        }
    })
}

/// Ouvre `patch_path`, lit et vérifie son en-tête contre la taille **signée** : rien de ce que le
/// patch annonce n'est alloué avant que l'en-tête soit validé.
fn open_patch(
    patch_path: &Path,
    expected_len: u64,
) -> Result<(std::fs::File, [u8; HEADER], Delta)> {
    let mut f = std::fs::File::open(patch_path)
        .map_err(|e| Error::io(patch_path.display().to_string(), e))?;
    let mut hdr = [0u8; HEADER];
    read_into(&mut f, &mut hdr).map_err(|_| Error::bad("IBDELTA1: en-tête incomplet"))?;
    let d = Delta::parse(&hdr)?;
    if d.out_len != expected_len {
        return Err(Error::bad(format!(
            "delta: {} octets annoncés, {expected_len} dans le manifeste signé",
            d.out_len
        )));
    }
    Ok((f, hdr, d))
}

impl Delta {
    /// Taille maximale d'un patch qui annonce cet en-tête : chaque opération coûte au plus
    /// [`OP_MAX_FIXED`] octets hors littéraux, et les littéraux ne dépassent pas la sortie annoncée.
    pub fn max_patch_len(&self) -> u64 {
        HEADER as u64 + u64::from(self.ops) * OP_MAX_FIXED + self.out_len
    }

    /// Lit l'en-tête sans appliquer le patch : de quoi refuser un patch absurde avant d'allouer.
    pub fn parse(patch: &[u8]) -> Result<Delta> {
        if patch.len() < HEADER {
            return Err(Error::bad("IBDELTA1: en-tête incomplet"));
        }
        if &patch[..8] != MAGIC {
            return Err(Error::bad("IBDELTA1: mauvaise magie"));
        }
        let mut at = 8;
        let out_len = u64_at(patch, &mut at)?;
        let mut out_sha = [0u8; 32];
        out_sha.copy_from_slice(take(patch, &mut at, 32)?);
        let ops = u32_at(patch, &mut at)?;
        if out_len == 0 || out_len > MAX_OUT {
            return Err(Error::bad(format!(
                "IBDELTA1: taille de sortie {out_len} hors du plafond {MAX_OUT}"
            )));
        }
        if ops == 0 || ops > MAX_OPS {
            return Err(Error::bad(format!(
                "IBDELTA1: {ops} opérations hors du plafond {MAX_OPS}"
            )));
        }
        Ok(Delta {
            out_len,
            out_sha,
            ops,
        })
    }

    /// Applique le patch à `base` et vérifie le résultat **avant** de le rendre.
    pub fn apply(&self, base: &[u8], patch: &[u8]) -> Result<Vec<u8>> {
        let mut at = HEADER;
        let cap = usize::try_from(self.out_len)
            .map_err(|_| Error::bad("IBDELTA1: taille de sortie non représentable"))?;
        let mut out: Vec<u8> = Vec::with_capacity(cap);
        for _ in 0..self.ops {
            let kind = take(patch, &mut at, 1)?[0];
            match kind {
                OP_COPY => {
                    let off = u64_at(patch, &mut at)?;
                    let len = u64_at(patch, &mut at)?;
                    let end = off
                        .checked_add(len)
                        .ok_or_else(|| Error::bad("IBDELTA1: copie qui déborde u64"))?;
                    if end > base.len() as u64 {
                        return Err(Error::bad(format!(
                            "IBDELTA1: copie {off}+{len} hors des {} octets de base",
                            base.len()
                        )));
                    }
                    if out.len() as u64 + len > self.out_len {
                        return Err(Error::bad("IBDELTA1: copie au-delà de la sortie annoncée"));
                    }
                    out.extend_from_slice(&base[off as usize..end as usize]);
                }
                OP_LIT => {
                    let len = u32_at(patch, &mut at)?;
                    if len > MAX_LIT {
                        return Err(Error::bad(format!(
                            "IBDELTA1: littéral {len} au-delà de {MAX_LIT}"
                        )));
                    }
                    if out.len() as u64 + len as u64 > self.out_len {
                        return Err(Error::bad(
                            "IBDELTA1: littéral au-delà de la sortie annoncée",
                        ));
                    }
                    let b = take(patch, &mut at, len as usize)?;
                    out.extend_from_slice(b);
                }
                other => {
                    return Err(Error::bad(format!("IBDELTA1: opération {other} inconnue")));
                }
            }
        }
        if out.len() as u64 != self.out_len {
            return Err(Error::bad(format!(
                "IBDELTA1: {} octets produits, {} annoncés",
                out.len(),
                self.out_len
            )));
        }
        if sha256(&out) != self.out_sha {
            return Err(Error::bad(
                "IBDELTA1: le résultat ne correspond pas au SHA-256 annoncé",
            ));
        }
        Ok(out)
    }

    /// Applique `patch_path` sur le fichier `base_path` et vérifie le résultat contre l'entrée
    /// **signée** du manifeste (`expected_sha256`, `expected_len`) — c'est la seule autorité.
    pub fn apply_file(
        patch_path: &Path,
        base_path: &Path,
        expected_sha256: &str,
        expected_len: u64,
    ) -> Result<Vec<u8>> {
        // le patch n'est pas signé : sa taille est bornée par son en-tête (validé contre la taille
        // signée) avant de le lire, jamais par ce que le fichier contient
        let (f, hdr, d) = open_patch(patch_path, expected_len)?;
        let cap = d.max_patch_len();
        let on_disk = f
            .metadata()
            .map_err(|e| Error::io(patch_path.display().to_string(), e))?
            .len();
        if on_disk > cap {
            return Err(Error::bad(format!(
                "IBDELTA1: patch de {on_disk} octets au-delà du plafond {cap} de son en-tête"
            )));
        }
        let mut patch = hdr.to_vec();
        // `take` : un fichier qui grandit après le `metadata` ne dépasse pas non plus le plafond
        f.take(cap + 1 - HEADER as u64)
            .read_to_end(&mut patch)
            .map_err(|e| Error::io(patch_path.display().to_string(), e))?;
        if patch.len() as u64 > cap {
            return Err(Error::bad(format!(
                "IBDELTA1: patch au-delà du plafond {cap} de son en-tête"
            )));
        }
        let base =
            std::fs::read(base_path).map_err(|e| Error::io(base_path.display().to_string(), e))?;
        let out = d.apply(&base, &patch)?;
        if crate::hex::hex_lower(&sha256(&out)) != expected_sha256.to_ascii_lowercase() {
            return Err(Error::bad(
                "delta: le résultat ne correspond pas au SHA-256 du manifeste signé",
            ));
        }
        Ok(out)
    }

    /// Applique `patch_path` sur `base_path` et écrit le résultat dans `out_path`
    /// (temporaire unique puis `rename`), **sans jamais charger le patch, la base ni la sortie
    /// entiers** (le patch est lu opération par opération) :
    /// un moteur de 200 Mo se reconstruit avec un tampon de [`MAX_LIT`], pas avec 400 Mo.
    /// Le SHA-256 est calculé pendant l'écriture ; un résultat qui ne correspond pas laisse le
    /// fichier de sortie absent, jamais à moitié écrit.
    pub fn apply_files(
        patch_path: &Path,
        base_path: &Path,
        out_path: &Path,
        expected_sha256: &str,
        expected_len: u64,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::{Seek, SeekFrom, Write};

        let (f, _, d) = open_patch(patch_path, expected_len)?;
        let mut patch = std::io::BufReader::with_capacity(64 << 10, f);
        let mut base = std::fs::File::open(base_path)
            .map_err(|e| Error::io(base_path.display().to_string(), e))?;
        let base_len = base
            .metadata()
            .map_err(|e| Error::io(base_path.display().to_string(), e))?
            .len();
        // unique dans le processus (compteur) et entre processus (pid) ; `create_new` ne reprend
        // jamais le fichier d'un autre, un reste d'un ancien processus de même pid est sauté
        let (tmp, mut out) = {
            let mut attempt = 0;
            loop {
                let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = out_path.with_extension(format!("delta-{}-{seq}", std::process::id()));
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp)
                {
                    Ok(f) => break (tmp, f),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                        attempt += 1;
                    }
                    Err(e) => return Err(Error::io(tmp.display().to_string(), e)),
                }
            }
        };
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; MAX_LIT as usize];
        let mut written = 0u64;

        let fail = |tmp: &Path, why: String| {
            let _ = std::fs::remove_file(tmp);
            Error::bad(why)
        };
        for _ in 0..d.ops {
            let kind = match read_n::<1>(&mut patch) {
                Ok(k) => k[0],
                Err(e) => return Err(fail(&tmp, e.to_string())),
            };
            match kind {
                OP_COPY => {
                    // every failure below must go through `fail`, or the half-written engine stays
                    // on disk next to the destination (a truncated patch used to leak 200 MB)
                    let off = match read_n::<8>(&mut patch) {
                        Ok(v) => u64::from_le_bytes(v),
                        Err(e) => return Err(fail(&tmp, e.to_string())),
                    };
                    let len = match read_n::<8>(&mut patch) {
                        Ok(v) => u64::from_le_bytes(v),
                        Err(e) => return Err(fail(&tmp, e.to_string())),
                    };
                    let end = match off.checked_add(len) {
                        Some(e) => e,
                        None => return Err(fail(&tmp, "IBDELTA1: copie qui déborde u64".into())),
                    };
                    if end > base_len {
                        return Err(fail(
                            &tmp,
                            format!(
                                "IBDELTA1: copie {off}+{len} hors des {base_len} octets de base"
                            ),
                        ));
                    }
                    if written + len > d.out_len {
                        return Err(fail(
                            &tmp,
                            "IBDELTA1: copie au-delà de la sortie annoncée".into(),
                        ));
                    }
                    if base.seek(SeekFrom::Start(off)).is_err() {
                        return Err(fail(&tmp, "IBDELTA1: base illisible".into()));
                    }
                    let mut left = len;
                    while left > 0 {
                        let want = left.min(buf.len() as u64) as usize;
                        if base.read_exact(&mut buf[..want]).is_err() {
                            return Err(fail(&tmp, "IBDELTA1: base tronquée".into()));
                        }
                        if out.write_all(&buf[..want]).is_err() {
                            return Err(fail(&tmp, "IBDELTA1: écriture de sortie".into()));
                        }
                        hasher.update(&buf[..want]);
                        left -= want as u64;
                    }
                    written += len;
                }
                OP_LIT => {
                    let len = match read_n::<4>(&mut patch) {
                        Ok(v) => u32::from_le_bytes(v),
                        Err(e) => return Err(fail(&tmp, e.to_string())),
                    };
                    if len > MAX_LIT || written + len as u64 > d.out_len {
                        return Err(fail(&tmp, "IBDELTA1: littéral hors bornes".into()));
                    }
                    // le littéral passe par le tampon de [`MAX_LIT`] : le patch n'est jamais en mémoire
                    let b = &mut buf[..len as usize];
                    if let Err(e) = read_into(&mut patch, b) {
                        return Err(fail(&tmp, e.to_string()));
                    }
                    if out.write_all(b).is_err() {
                        return Err(fail(&tmp, "IBDELTA1: écriture de sortie".into()));
                    }
                    hasher.update(b);
                    written += len as u64;
                }
                other => {
                    return Err(fail(&tmp, format!("IBDELTA1: opération {other} inconnue")));
                }
            }
        }
        if written != d.out_len {
            return Err(fail(
                &tmp,
                format!(
                    "IBDELTA1: {written} octets produits, {} annoncés",
                    d.out_len
                ),
            ));
        }
        if crate::hex::hex_lower(&hasher.finalize()) != expected_sha256.to_ascii_lowercase() {
            return Err(fail(
                &tmp,
                "delta: le résultat ne correspond pas au SHA-256 du manifeste signé".into(),
            ));
        }
        if let Err(e) = out.sync_all() {
            return Err(fail(&tmp, format!("sync de la sortie : {e}")));
        }
        drop(out);
        if let Err(e) = std::fs::rename(&tmp, out_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::io(out_path.display().to_string(), e));
        }
        Ok(())
    }
}

/// Construit un patch de `base` vers `target` (blocs de [`BLOCK`] identifiés par leur SHA-256).
pub fn create(base: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    if target.len() as u64 > MAX_OUT {
        return Err(Error::bad("IBDELTA1: cible au-delà du plafond"));
    }
    // index des blocs de la base par empreinte
    let mut index: std::collections::HashMap<[u8; 32], Vec<usize>> =
        std::collections::HashMap::new();
    let mut off = 0usize;
    while off < base.len() {
        let end = (off + BLOCK).min(base.len());
        if end - off == BLOCK {
            index.entry(sha256(&base[off..end])).or_default().push(off);
        }
        off = end;
    }
    let mut ops: Vec<Vec<u8>> = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let flush = |pending: &mut Vec<u8>, ops: &mut Vec<Vec<u8>>| {
        while !pending.is_empty() {
            let n = pending.len().min(MAX_LIT as usize);
            let mut op = vec![OP_LIT];
            op.extend_from_slice(&(n as u32).to_le_bytes());
            op.extend_from_slice(&pending[..n]);
            pending.drain(..n);
            ops.push(op);
        }
    };
    let mut off = 0usize;
    while off < target.len() {
        let end = (off + BLOCK).min(target.len());
        let mut copied = false;
        if end - off == BLOCK
            && let Some(list) = index.get(&sha256(&target[off..end]))
            && let Some(b) = list.first().copied()
        {
            flush(&mut pending, &mut ops);
            let mut op = vec![OP_COPY];
            op.extend_from_slice(&(b as u64).to_le_bytes());
            op.extend_from_slice(&(BLOCK as u64).to_le_bytes());
            ops.push(op);
            copied = true;
        }
        if !copied {
            pending.extend_from_slice(&target[off..end]);
        }
        off = end;
    }
    flush(&mut pending, &mut ops);
    if ops.len() > MAX_OPS as usize {
        return Err(Error::bad(format!(
            "IBDELTA1: {} opérations, plafond {MAX_OPS}",
            ops.len()
        )));
    }
    let mut out = Vec::with_capacity(HEADER + ops.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(target.len() as u64).to_le_bytes());
    out.extend_from_slice(&sha256(target));
    out.extend_from_slice(&(ops.len() as u32).to_le_bytes());
    for op in &ops {
        out.extend_from_slice(op);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Données pseudo-aléatoires reproductibles (même générateur que les autres tests du dépôt).
    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 16) as u8
            })
            .collect()
    }

    fn edited(base: &[u8]) -> Vec<u8> {
        let mut t = base.to_vec();
        t[100..104].copy_from_slice(b"EDIT");
        t[70_000..70_004].copy_from_slice(b"more");
        let mid = t.len() / 2;
        t[mid] ^= 0xFF;
        t.extend_from_slice(b"appended tail");
        t
    }

    #[test]
    fn a_few_edits_cost_a_fraction_of_the_target() {
        let base = noise(2 << 20, 7);
        let target = edited(&base);
        let patch = create(&base, &target).unwrap();
        assert!(
            patch.len() < target.len() / 10,
            "patch {} pour une cible de {}",
            patch.len(),
            target.len()
        );
        assert_eq!(Delta::parse(&patch).unwrap().out_len, target.len() as u64);
        assert_eq!(
            Delta::parse(&patch).unwrap().apply(&base, &patch).unwrap(),
            target
        );
    }

    #[test]
    fn a_target_that_is_entirely_new_is_still_a_valid_patch() {
        let base = noise(300_000, 1);
        let target = noise(200_000, 2);
        let patch = create(&base, &target).unwrap();
        assert_eq!(
            Delta::parse(&patch).unwrap().apply(&base, &patch).unwrap(),
            target
        );
    }

    #[test]
    fn a_patch_that_announces_more_than_the_cap_is_refused_before_allocating() {
        let mut p = Vec::new();
        p.extend_from_slice(MAGIC);
        p.extend_from_slice(&(MAX_OUT + 1).to_le_bytes());
        p.extend_from_slice(&[0u8; 32]);
        p.extend_from_slice(&1u32.to_le_bytes());
        let e = Delta::parse(&p).unwrap_err().to_string();
        assert!(e.contains("plafond"), "{e}");
    }

    #[test]
    fn an_absurd_operation_count_is_refused() {
        let mut p = Vec::new();
        p.extend_from_slice(MAGIC);
        p.extend_from_slice(&16u64.to_le_bytes());
        p.extend_from_slice(&[0u8; 32]);
        p.extend_from_slice(&(MAX_OPS + 1).to_le_bytes());
        assert!(Delta::parse(&p).is_err());
    }

    #[test]
    fn a_copy_outside_the_base_is_refused() {
        let base = vec![0u8; 1024];
        let mut p = Vec::new();
        p.extend_from_slice(MAGIC);
        p.extend_from_slice(&1024u64.to_le_bytes());
        p.extend_from_slice(&sha256(&base));
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(OP_COPY);
        p.extend_from_slice(&1000u64.to_le_bytes()); // 1000 + 64 > 1024
        p.extend_from_slice(&64u64.to_le_bytes());
        let d = Delta::parse(&p).unwrap();
        let e = d.apply(&base, &p).unwrap_err().to_string();
        assert!(e.contains("hors des 1024 octets"), "{e}");
    }

    #[test]
    fn a_copy_that_wraps_u64_is_refused() {
        let base = vec![0u8; 64];
        let mut p = Vec::new();
        p.extend_from_slice(MAGIC);
        p.extend_from_slice(&8u64.to_le_bytes());
        p.extend_from_slice(&[0u8; 32]);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(OP_COPY);
        p.extend_from_slice(&u64::MAX.to_le_bytes());
        p.extend_from_slice(&2u64.to_le_bytes());
        let d = Delta::parse(&p).unwrap();
        assert!(d.apply(&base, &p).is_err());
    }

    #[test]
    fn a_truncated_patch_is_an_error_not_a_panic() {
        let base = noise(200_000, 3);
        let target = edited(&base);
        let patch = create(&base, &target).unwrap();
        for cut in [HEADER, HEADER + 1, patch.len() / 2, patch.len() - 1] {
            let d = Delta::parse(&patch[..cut]);
            // l'en-tête peut rester lisible : l'application doit alors échouer proprement
            if let Ok(d) = d {
                assert!(d.apply(&base, &patch[..cut]).is_err(), "cut {cut}");
            }
        }
    }

    #[test]
    fn a_result_that_does_not_match_its_hash_is_refused() {
        let base = noise(100_000, 4);
        let target = edited(&base);
        let mut patch = create(&base, &target).unwrap();
        // un octet de la cible annoncée change : les octets produits ne correspondent plus
        patch[16] ^= 0x01;
        let d = Delta::parse(&patch).unwrap();
        let e = d.apply(&base, &patch).unwrap_err().to_string();
        assert!(e.contains("SHA-256 annoncé"), "{e}");
    }

    #[test]
    fn an_unknown_operation_is_refused() {
        let base = vec![0u8; 32];
        let mut p = Vec::new();
        p.extend_from_slice(MAGIC);
        p.extend_from_slice(&32u64.to_le_bytes());
        p.extend_from_slice(&[0u8; 32]);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(9);
        let d = Delta::parse(&p).unwrap();
        assert!(d.apply(&base, &p).is_err());
    }

    #[test]
    fn a_truncated_patch_leaves_no_temporary_beside_the_destination() {
        // patch coupé en plein milieu : la lecture des opérandes échoue après plusieurs Mo écrits,
        // et c'est exactement le cas qui laissait `host.delta-<pid>` sur le disque
        let base = noise(4 << 20, 12);
        let target = edited(&base);
        let full = create(&base, &target).unwrap();
        let d = std::env::temp_dir().join(format!("hc-ota-delta-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let bp = d.join("base.dylib");
        let pp = d.join("cut.ibdelta");
        let op = d.join("out.dylib");
        std::fs::write(&bp, &base).unwrap();
        std::fs::write(&pp, &full[..full.len() - 7]).unwrap();
        let good = crate::hex::hex_lower(&sha256(&target));
        assert!(Delta::apply_files(&pp, &bp, &op, &good, target.len() as u64).is_err());
        assert!(!op.exists());
        let leftovers: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("delta-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_streamed_apply_never_loads_the_engine_and_leaves_nothing_half_written() {
        // 8 Mio de base : plus grand que MAX_LIT, donc les copies passent par plusieurs tampons
        let base = noise(8 << 20, 11);
        let target = edited(&base);
        let d = std::env::temp_dir().join(format!("hc-ota-delta-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let bp = d.join("base.dylib");
        let pp = d.join("b.ibdelta");
        let op = d.join("out.dylib");
        std::fs::write(&bp, &base).unwrap();
        std::fs::write(&pp, create(&base, &target).unwrap()).unwrap();
        let good = crate::hex::hex_lower(&sha256(&target));

        Delta::apply_files(&pp, &bp, &op, &good, target.len() as u64).unwrap();
        assert_eq!(std::fs::read(&op).unwrap(), target);

        // un SHA signé qui ne correspond pas : la sortie ne doit pas exister du tout
        let bad = d.join("out-bad.dylib");
        assert!(Delta::apply_files(&pp, &bp, &bad, &"1".repeat(64), target.len() as u64).is_err());
        assert!(!bad.exists(), "aucun fichier à moitié écrit ne doit rester");
        // et aucun temporaire non plus
        let temps: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("delta-"))
            .collect();
        assert!(
            temps.is_empty(),
            "{:?}",
            temps.iter().map(|e| e.file_name()).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_patch_file_larger_than_its_header_allows_is_refused_before_reading_it() {
        let base = noise(100_000, 6);
        let target = edited(&base);
        let mut patch = create(&base, &target).unwrap();
        let cap = Delta::parse(&patch).unwrap().max_patch_len();
        assert!(patch.len() as u64 <= cap);
        let dir = std::env::temp_dir().join(format!("hc-ota-delta-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bp = dir.join("base.dylib");
        let pp = dir.join("big.ibdelta");
        std::fs::write(&bp, &base).unwrap();
        patch.resize(cap as usize + 1, 0);
        std::fs::write(&pp, &patch).unwrap();
        let good = crate::hex::hex_lower(&sha256(&target));
        let e = Delta::apply_file(&pp, &bp, &good, target.len() as u64)
            .unwrap_err()
            .to_string();
        assert!(e.contains("plafond"), "{e}");
        // le flux lit opération par opération : une queue en trop n'est jamais lue
        let op = dir.join("out.dylib");
        Delta::apply_files(&pp, &bp, &op, &good, target.len() as u64).unwrap();
        assert_eq!(std::fs::read(&op).unwrap(), target);
        // un en-tête incomplet reste un refus propre
        std::fs::write(&pp, &patch[..HEADER - 1]).unwrap();
        assert!(Delta::apply_file(&pp, &bp, &good, target.len() as u64).is_err());
        assert!(Delta::apply_files(&pp, &bp, &op, &good, target.len() as u64).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_streamed_applies_to_one_destination_use_distinct_temporaries() {
        let base = noise(4 << 20, 13);
        let target = edited(&base);
        let dir = std::env::temp_dir().join(format!("hc-ota-delta-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bp = dir.join("base.dylib");
        let pp = dir.join("b.ibdelta");
        let op = dir.join("out.dylib");
        std::fs::write(&bp, &base).unwrap();
        std::fs::write(&pp, create(&base, &target).unwrap()).unwrap();
        let good = crate::hex::hex_lower(&sha256(&target));
        // l'ancien nom (`delta-<pid>`) était partagé par les fils : un `File::create` tronquait
        // le temporaire d'un autre, qui renommait alors un moteur à moitié écrit ou échouait
        let stale = op.with_extension(format!("delta-{}", std::process::id()));
        std::fs::write(&stale, b"autre").unwrap();
        std::thread::scope(|s| {
            let hs: Vec<_> = (0..4)
                .map(|_| s.spawn(|| Delta::apply_files(&pp, &bp, &op, &good, target.len() as u64)))
                .collect();
            for h in hs {
                h.join().unwrap().unwrap();
            }
        });
        assert_eq!(std::fs::read(&op).unwrap(), target);
        assert_eq!(std::fs::read(&stale).unwrap(), b"autre");
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| {
                n.contains("delta-") && !n.ends_with(&format!("delta-{}", std::process::id()))
            })
            .collect();
        assert!(temps.is_empty(), "{temps:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_entry_point_checks_the_signed_manifest_entry() {
        let base = noise(400_000, 5);
        let target = edited(&base);
        let dir = std::env::temp_dir().join(format!("hc-ota-delta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bp = dir.join("base.dylib");
        let pp = dir.join("base.ibdelta");
        std::fs::write(&bp, &base).unwrap();
        std::fs::write(&pp, create(&base, &target).unwrap()).unwrap();
        let good = crate::hex::hex_lower(&sha256(&target));

        let got = Delta::apply_file(&pp, &bp, &good, target.len() as u64).unwrap();
        assert_eq!(got, target);

        // une cible signée différente : refus
        assert!(Delta::apply_file(&pp, &bp, &"0".repeat(64), target.len() as u64).is_err());
        // une taille signée différente : refus
        assert!(Delta::apply_file(&pp, &bp, &good, target.len() as u64 + 1).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
