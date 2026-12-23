//! Lecture distante pour DirectArchive : une image qui reste sur le Mac ou le NAS.
//!
//! [`RemoteImage`] branche [`RemoteRangeCache`] derrière un [`RangeSource`] et ajoute les trois
//! choses sans lesquelles un jeu ne peut pas tourner sur un fichier distant :
//!
//! * **une échéance par bloc** — un invité qui lit attend un `pread`; si la source ne répond pas,
//!   on rend une erreur au lieu de figer le jeu (`read_at_bounded`, `TimedOut`) ;
//! * **un repli local** — quand la source échoue ou dépasse son échéance, l'octet est relu dans une
//!   image locale (une extraction partielle, un ancien téléchargement), et la partie continue ;
//! * **les extents appris** — les blocs réellement lus sont comptés, persistés à côté du cache, et
//!   préchargés au lancement suivant (`prefetch`), dans un budget borné. C'est ce qui transforme
//!   « 8 Go de stockage en moins » en « aussi rapide qu'une extraction ».
//!
//! Rien ici ne bloque indéfiniment : toute attente est bornée par `per_block`, et toute erreur
//! remonte (`io::Error`), elle n'est jamais avalée.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::remote_cache::{RemoteCacheConfig, RemoteCacheStats, RemoteRangeCache};

/// Une source de plages : le disque d'un Mac, un NAS en SFTP, une socket LAN.
pub trait RangeSource: Send + Sync {
    /// Taille totale de l'image servie.
    fn len(&self) -> u64;
    /// Vrai pour une image vide (clippy l'exige dès qu'un `len` existe).
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Exactement `len` octets à `off`. Doit revenir (succès ou erreur) avant `deadline` : c'est
    /// à l'implémentation de poser les délais de socket, la couche cache ne peut pas l'interrompre.
    fn read_range(&self, off: u64, len: usize, deadline: Instant) -> std::io::Result<Vec<u8>>;
}

/// Réglages d'une image distante.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub cache_dir: PathBuf,
    pub block_size: usize,
    /// Plafond du cache disque (1 à 2 Go en pratique).
    pub max_bytes: u64,
    /// Échéance d'un bloc ; au-delà, erreur et repli.
    pub per_block: Duration,
    /// Fichier des extents appris.
    pub learn_path: PathBuf,
    /// Image locale de repli (facultative), servie quand la source échoue.
    pub fallback: Option<PathBuf>,
}

impl RemoteConfig {
    /// Réglages par défaut : blocs de 1 Mio, cache de 1,5 Gio, 2 s par bloc.
    pub fn new(cache_dir: impl Into<PathBuf>) -> RemoteConfig {
        let dir = cache_dir.into();
        RemoteConfig {
            learn_path: dir.join("learned.tsv"),
            cache_dir: dir,
            block_size: 1 << 20,
            max_bytes: 1536 << 20,
            per_block: Duration::from_secs(2),
            fallback: None,
        }
    }
}

/// Nombre maximal d'extents mémorisés (le fichier reste petit et borné).
pub const MAX_LEARNED: usize = 4096;

/// Intervalle minimal entre deux réécritures de `learned.tsv` : un démarrage lit des milliers de
/// blocs, et réécrire le fichier à chaque lecture coûtait une écriture disque par `pread`.
const LEARN_PERSIST_EVERY: Duration = Duration::from_secs(5);

/// Extents appris et état de leur persistance.
struct Learned {
    blocks: BTreeMap<u64, u32>,
    /// Vrai quand `blocks` a changé depuis la dernière écriture.
    dirty: bool,
    last_write: Instant,
}

/// Une image distante montée : cache borné + source + repli + extents appris.
pub struct RemoteImage {
    cache: RemoteRangeCache,
    source: Arc<dyn RangeSource>,
    cfg: RemoteConfig,
    learned: Mutex<Learned>,
    /// Sérialise les écritures de `learned.tsv` (prise hors du verrou `learned`, pour qu'une
    /// lecture n'attende jamais le disque).
    learn_write: Mutex<()>,
    timeouts: Mutex<u64>,
    fallbacks: Mutex<u64>,
    prefetched: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for RemoteImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteImage")
            .field("cache", &self.cache)
            .field("learned", &self.learned_block_count())
            .finish()
    }
}

/// Compteurs d'une image distante, pour `ibuilder_direct_stats` et les tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoteStats {
    pub cache: RemoteCacheStats,
    pub timeouts: u64,
    pub fallbacks: u64,
    pub prefetched_bytes: u64,
    pub learned_blocks: usize,
}

impl RemoteImage {
    /// Monte l'image : crée le cache, lit les extents appris.
    pub fn mount(cfg: RemoteConfig, source: Arc<dyn RangeSource>) -> std::io::Result<RemoteImage> {
        let cache = RemoteRangeCache::new(
            RemoteCacheConfig {
                cache_dir: cfg.cache_dir.clone(),
                block_size: cfg.block_size,
                max_bytes: cfg.max_bytes,
            },
            source.len(),
        )?;
        let learned = read_learned(
            &cfg.learn_path,
            source.len(),
            cfg.block_size.max(4096) as u64,
        );
        Ok(RemoteImage {
            cache,
            source,
            cfg,
            learned: Mutex::new(Learned {
                blocks: learned,
                dirty: false,
                last_write: Instant::now(),
            }),
            learn_write: Mutex::new(()),
            timeouts: Mutex::new(0),
            fallbacks: Mutex::new(0),
            prefetched: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub fn size(&self) -> u64 {
        self.source.len()
    }

    /// Lit `buf.len()` octets à `off`, avec échéance par bloc et repli local.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if off >= self.size() || buf.is_empty() {
            return Ok(0);
        }
        let per_block = self.cfg.per_block;
        let source = self.source.clone();
        let fetch = move |o: u64, n: usize| {
            let deadline = Instant::now() + per_block;
            source.read_range(o, n, deadline)
        };
        match self.cache.read_at_bounded(off, buf, per_block, fetch) {
            Ok(n) => {
                self.note_read(off, n);
                Ok(n)
            }
            Err(e) => {
                let timed_out = e.kind() == std::io::ErrorKind::TimedOut;
                if timed_out {
                    *self.timeouts.lock().unwrap() += 1;
                }
                match self.read_fallback(off, buf) {
                    Ok(n) => {
                        *self.fallbacks.lock().unwrap() += 1;
                        self.note_read(off, n);
                        Ok(n)
                    }
                    Err(_) => Err(std::io::Error::new(
                        e.kind(),
                        format!(
                            "lecture distante à 0x{off:x}+0x{:x} : {e}{}",
                            buf.len(),
                            if timed_out {
                                " (échéance dépassée)"
                            } else {
                                ""
                            }
                        ),
                    )),
                }
            }
        }
    }

    fn read_fallback(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(p) = self.cfg.fallback.as_ref() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "pas d'image de repli",
            ));
        };
        let mut f = File::open(p)?;
        f.seek(SeekFrom::Start(off))?;
        let mut done = 0usize;
        while done < buf.len() {
            let n = f.read(&mut buf[done..])?;
            if n == 0 {
                break;
            }
            done += n;
        }
        if done == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} ne couvre pas 0x{off:x}", p.display()),
            ));
        }
        Ok(done)
    }

    fn note_read(&self, off: u64, len: usize) {
        let bsz = self.cfg.block_size.max(4096) as u64;
        {
            let mut l = self.learned.lock().unwrap();
            let first = off / bsz;
            let last = (off + len as u64 - 1) / bsz;
            for blk in first..=last {
                let e = l.blocks.entry(blk).or_insert(0);
                *e = e.saturating_add(1);
            }
            if l.blocks.len() > MAX_LEARNED {
                // garde les plus lus : un tri par compte décroissant, on coupe la queue
                let mut v: Vec<(u64, u32)> = l.blocks.iter().map(|(k, c)| (*k, *c)).collect();
                v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                v.truncate(MAX_LEARNED);
                l.blocks = v.into_iter().collect();
            }
            l.dirty = true;
        }
        let _ = self.persist_learned(false);
    }

    /// Écrit `learned.tsv` s'il a changé : au plus une fois par [`LEARN_PERSIST_EVERY`], sauf
    /// `force` (flush explicite, démontage). L'écriture se fait hors du verrou des extents.
    fn persist_learned(&self, force: bool) -> std::io::Result<()> {
        let _writer = if force {
            self.learn_write.lock().unwrap()
        } else {
            // une écriture est déjà en cours : elle reprendra ce qui manque la fois suivante
            let Ok(w) = self.learn_write.try_lock() else {
                return Ok(());
            };
            w
        };
        let snapshot = {
            let mut l = self.learned.lock().unwrap();
            if !l.dirty || (!force && l.last_write.elapsed() < LEARN_PERSIST_EVERY) {
                return Ok(());
            }
            l.dirty = false;
            l.last_write = Instant::now();
            l.blocks.clone()
        };
        let res = write_learned(&self.cfg.learn_path, &snapshot);
        if res.is_err() {
            self.learned.lock().unwrap().dirty = true;
        }
        res
    }

    /// Écrit tout de suite les extents appris qui ne sont pas encore sur le disque.
    pub fn flush_learned(&self) -> std::io::Result<()> {
        self.persist_learned(true)
    }

    /// Blocs appris, du plus lu au moins lu.
    pub fn learned(&self) -> Vec<(u64, u32)> {
        let mut v: Vec<(u64, u32)> = self
            .learned
            .lock()
            .unwrap()
            .blocks
            .iter()
            .map(|(k, c)| (*k, *c))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    fn learned_block_count(&self) -> usize {
        self.learned.lock().unwrap().blocks.len()
    }

    /// Précharge les blocs appris, en s'arrêtant au budget (octets réellement téléchargés).
    pub fn prefetch(&self, budget: u64) -> u64 {
        let bsz = self.cfg.block_size.max(4096) as u64;
        let mut spent = 0u64;
        for (blk, _) in self.learned() {
            if spent.saturating_add(bsz) > budget {
                break;
            }
            // un numéro de bloc absurde (fichier abîmé) ne doit pas déborder
            let Some(off) = blk.checked_mul(bsz) else {
                continue;
            };
            if off >= self.size() {
                continue;
            }
            let len = (self.size() - off).min(bsz) as usize;
            let deadline = Instant::now() + self.cfg.per_block;
            let fetch = |o: u64, n: usize| self.source.read_range(o, n, deadline);
            if self.cache.read_at(off, &mut vec![0u8; len], fetch).is_ok() {
                spent += len as u64;
            }
        }
        self.prefetched
            .fetch_add(spent, std::sync::atomic::Ordering::Relaxed);
        spent
    }

    /// Épingle les `n` blocs les plus lus (ceux du démarrage) : ils ne seront pas évincés.
    pub fn pin_hot(&self, n: usize) -> usize {
        let mut pinned = 0usize;
        for (blk, _) in self.learned().into_iter().take(n) {
            if self.cache.pin(blk, true) {
                pinned += 1;
            }
        }
        pinned
    }

    pub fn stats(&self) -> RemoteStats {
        // les lectures ont pu s'arrêter avant l'échéance : le relevé périodique rattrape l'écriture
        let _ = self.persist_learned(false);
        RemoteStats {
            cache: self.cache.stats(),
            timeouts: *self.timeouts.lock().unwrap(),
            fallbacks: *self.fallbacks.lock().unwrap(),
            prefetched_bytes: self.prefetched.load(std::sync::atomic::Ordering::Relaxed),
            learned_blocks: self.learned_block_count(),
        }
    }

    /// Octets réellement présents dans le cache (bornés par `max_bytes`).
    pub fn cached_bytes(&self) -> u64 {
        self.cache.stats().bytes_cached
    }
}

impl Drop for RemoteImage {
    /// Démontage : les extents appris depuis la dernière écriture ne sont pas perdus.
    fn drop(&mut self) {
        let _ = self.persist_learned(true);
    }
}

/// Relit les extents appris ; un bloc hors de l'image (`blk * bsz >= image_len`, fichier abîmé ou
/// d'une autre image) est ignoré, il ne doit jamais atteindre un calcul d'offset.
fn read_learned(path: &Path, image_len: u64, bsz: u64) -> BTreeMap<u64, u32> {
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return out;
    };
    for line in text.lines().take(MAX_LEARNED) {
        let mut it = line.split('\t');
        if let (Some(b), Some(c)) = (it.next(), it.next())
            && let (Ok(b), Ok(c)) = (b.parse::<u64>(), c.parse::<u32>())
            && b.checked_mul(bsz).is_some_and(|off| off < image_len)
        {
            out.insert(b, c);
        }
    }
    out
}

fn write_learned(path: &Path, learned: &BTreeMap<u64, u32>) -> std::io::Result<()> {
    let mut text = String::with_capacity(learned.len() * 16);
    for (b, c) in learned {
        text.push_str(&format!("{b}\t{c}\n"));
    }
    // unique temp + rename: a half-written file must never be read back
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}.{seq}", std::process::id()));
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Src {
        data: Vec<u8>,
        delay: Duration,
        fail: bool,
    }

    impl RangeSource for Src {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_range(&self, off: u64, len: usize, _deadline: Instant) -> std::io::Result<Vec<u8>> {
            std::thread::sleep(self.delay);
            if self.fail {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "câble débranché",
                ));
            }
            let end = (off as usize + len).min(self.data.len());
            if off as usize >= end {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "hors de l'image",
                ));
            }
            Ok(self.data[off as usize..end].to_vec())
        }
    }

    fn image(_tag: &str) -> Vec<u8> {
        let n = 8 * 4096;
        (0..n).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn dir(tag: &str) -> PathBuf {
        let d = ibuilder_testkit::temp_dir()
            .join(format!("hc-lan-remote-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn cfg(d: &Path) -> RemoteConfig {
        let mut c = RemoteConfig::new(d);
        c.block_size = 4096;
        c.max_bytes = 64 << 10;
        // large: a loaded CI machine can take more than 50 ms for one block; the timeout test sets its own
        c.per_block = Duration::from_secs(5);
        c
    }

    #[test]
    fn a_source_that_does_not_answer_is_an_error_not_a_hang() {
        let d = dir("slow");
        let data = image("slow");
        let mut c = cfg(&d);
        c.per_block = Duration::from_millis(20);
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::from_millis(120),
            fail: false,
        });
        let img = RemoteImage::mount(c, src).unwrap();
        let t0 = Instant::now();
        let mut buf = vec![0u8; 4096];
        let e = img.read_at(0, &mut buf).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
        assert!(
            t0.elapsed() < Duration::from_millis(400),
            "a attendu {:?}",
            t0.elapsed()
        );
        assert_eq!(img.stats().timeouts, 1);
    }

    #[test]
    fn a_cut_falls_back_to_the_local_image() {
        let d = dir("cut");
        let data = image("cut");
        let mirror = d.join("mirror.img");
        fs::write(&mirror, &data).unwrap();
        let mut c = cfg(&d);
        c.fallback = Some(mirror);
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::ZERO,
            fail: true,
        });
        let img = RemoteImage::mount(c, src).unwrap();
        let mut buf = vec![0u8; 8192];
        assert_eq!(img.read_at(4096, &mut buf).unwrap(), 8192);
        assert_eq!(&buf[..], &data[4096..4096 + 8192]);
        assert_eq!(img.stats().fallbacks, 1);
    }

    #[test]
    fn a_cut_without_a_mirror_is_an_error_not_a_panic() {
        let d = dir("cut2");
        let data = image("cut2");
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::ZERO,
            fail: true,
        });
        let img = RemoteImage::mount(cfg(&d), src).unwrap();
        let mut buf = vec![0u8; 4096];
        let e = img.read_at(0, &mut buf).unwrap_err();
        assert!(e.to_string().contains("0x0"), "{e}");
        assert_eq!(img.stats().fallbacks, 0);
    }

    #[test]
    fn a_corrupt_cached_block_is_refetched_instead_of_served() {
        let d = dir("rot");
        let data = image("rot");
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::ZERO,
            fail: false,
        });
        let img = RemoteImage::mount(cfg(&d), src).unwrap();
        let mut buf = vec![0u8; 4096];
        img.read_at(0, &mut buf).unwrap();
        // abîme le bloc 0 sur le disque, sans toucher à son en-tête
        let blk = d.join(format!("blk_{:016x}.bin", 0u64));
        let mut bytes = fs::read(&blk).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&blk, &bytes).unwrap();
        let mut again = vec![0u8; 4096];
        assert_eq!(img.read_at(0, &mut again).unwrap(), 4096);
        assert_eq!(
            again,
            &data[..4096],
            "le bloc corrompu ne doit pas atteindre le jeu"
        );
        assert_eq!(img.stats().cache.corrupt, 1);
    }

    #[test]
    fn the_cache_stays_under_its_cap_while_pinned_blocks_survive() {
        let d = dir("cap");
        let data = image("cap");
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::ZERO,
            fail: false,
        });
        let img = RemoteImage::mount(cfg(&d), src).unwrap();
        let mut buf = vec![0u8; 4096];
        img.read_at(0, &mut buf).unwrap();
        assert!(img.cache.pin(0, true), "le bloc 0 doit s'épingler");
        for i in 0..32u64 {
            img.read_at(i * 4096, &mut buf).unwrap();
        }
        assert!(
            img.cached_bytes() <= 64 << 10,
            "cache {} > plafond",
            img.cached_bytes()
        );
        assert!(
            d.join(format!("blk_{:016x}.bin", 0u64)).exists(),
            "un bloc épinglé ne doit pas être évincé"
        );
    }

    #[test]
    fn learned_blocks_are_remembered_and_prefetched_within_a_budget() {
        let d = dir("learn");
        let data = image("learn");
        let src = Arc::new(Src {
            data: data.clone(),
            delay: Duration::ZERO,
            fail: false,
        });
        let img = RemoteImage::mount(cfg(&d), src.clone()).unwrap();
        let mut buf = vec![0u8; 4096];
        for i in 3..6u64 {
            img.read_at(i * 4096, &mut buf).unwrap();
        }
        let learned = img.learned();
        assert_eq!(learned.len(), 3, "{learned:?}");
        drop(img);

        // remontage : les extents sont relus du disque, puis préchargés dans le budget
        let img2 = RemoteImage::mount(
            RemoteConfig {
                learn_path: d.join("learned.tsv"),
                ..cfg(&d)
            },
            src,
        )
        .unwrap();
        assert_eq!(img2.learned().len(), 3);
        let spent = img2.prefetch(2 * 4096);
        assert!(spent <= 2 * 4096, "préchargement {spent} hors budget");
        assert!(spent >= 4096);
    }

    #[test]
    fn learned_extents_are_not_rewritten_on_every_read() {
        let d = dir("learn-lazy");
        let data = image("learn-lazy");
        let src = Arc::new(Src {
            data,
            delay: Duration::ZERO,
            fail: false,
        });
        let c = cfg(&d);
        let path = c.learn_path.clone();
        let img = RemoteImage::mount(c, src).unwrap();
        let mut buf = vec![0u8; 4096];
        for i in 0..4u64 {
            img.read_at(i * 4096, &mut buf).unwrap();
        }
        // moins de LEARN_PERSIST_EVERY après le montage : aucune écriture par lecture
        assert!(!path.exists(), "learned.tsv réécrit à chaque lecture");
        img.flush_learned().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 4);
        img.read_at(5 * 4096, &mut buf).unwrap();
        drop(img);
        // le démontage écrit ce qui restait
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 5);
    }

    #[test]
    fn a_corrupt_learned_file_with_huge_blocks_does_not_overflow() {
        let d = dir("learn-huge");
        let data = image("learn-huge");
        let c = cfg(&d);
        fs::write(
            &c.learn_path,
            format!("{}\t9\n{}\t8\n99\t7\n3\t1\n", u64::MAX, u64::MAX / 4096 + 1),
        )
        .unwrap();
        let src = Arc::new(Src {
            data,
            delay: Duration::ZERO,
            fail: false,
        });
        let img = RemoteImage::mount(c, src).unwrap();
        // seuls les blocs dans l'image survivent (99 * 4096 dépasse les 8 blocs de l'image)
        assert_eq!(img.learned(), vec![(3, 1)]);
        assert_eq!(img.prefetch(u64::MAX), 4096);
    }
}
