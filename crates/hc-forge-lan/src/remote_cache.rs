//! Bounded disk + memory LRU range cache for experimental Remote DirectArchive (LAN/SFTP).
//!
//! Fetches fixed-size aligned blocks on cache miss via a caller-supplied range callback,
//! keeping total cached bytes on disk/memory under `max_bytes`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// SHA-256 du contenu d'un bloc : l'en-tête écrit avec les données.
fn block_sha(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

#[derive(Debug, Clone)]
pub struct RemoteCacheConfig {
    pub cache_dir: PathBuf,
    pub block_size: usize,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoteCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub bytes_fetched: u64,
    pub bytes_cached: u64,
    /// Blocs relus dont le contenu ne correspondait pas à son empreinte (bit rot, écriture
    /// partielle): traités comme des ratés et retéléchargés, jamais servis au jeu.
    pub corrupt: u64,
}

struct CacheState {
    /// Bloc -> (fichier, octets comptés dans `used_bytes`): la taille comptée à l'insertion est
    /// celle qu'on retire, même si le fichier a été tronqué ou altéré depuis.
    entries: HashMap<u64, (PathBuf, u64)>,
    order: VecDeque<u64>,
    /// Blocs épinglés: le jeu les relit au démarrage, on ne les évince pas.
    pinned: HashSet<u64>,
    used_bytes: u64,
    stats: RemoteCacheStats,
}

/// Thread-safe bounded disk LRU cache for remote range reads.
pub struct RemoteRangeCache {
    cfg: RemoteCacheConfig,
    total_size: u64,
    state: Mutex<CacheState>,
}

impl fmt::Debug for RemoteRangeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteRangeCache")
            .field("cache_dir", &self.cfg.cache_dir)
            .field("block_size", &self.cfg.block_size)
            .field("max_bytes", &self.cfg.max_bytes)
            .field("total_size", &self.total_size)
            .finish()
    }
}

impl RemoteRangeCache {
    pub fn new(cfg: RemoteCacheConfig, total_size: u64) -> std::io::Result<Self> {
        fs::create_dir_all(&cfg.cache_dir)?;
        let cache = RemoteRangeCache {
            cfg,
            total_size,
            state: Mutex::new(CacheState {
                entries: HashMap::new(),
                order: VecDeque::new(),
                pinned: HashSet::new(),
                used_bytes: 0,
                stats: RemoteCacheStats::default(),
            }),
        };
        cache.adopt_existing_blocks()?;
        Ok(cache)
    }

    /// Reprend les `blk_<hex>.bin` laissés par un montage précédent : ils comptent dans
    /// `max_bytes` (sinon le disque grossit d'un montage à l'autre) et sont réutilisés. Les
    /// `.blk_*.tmp` orphelins sont supprimés, un fichier qui ne peut pas être un bloc de cette
    /// image aussi, puis on évince les plus anciens jusqu'au plafond. Le contenu n'est pas relu
    /// ici : un bloc altéré est détecté par son empreinte à la lecture, et traité comme un raté.
    fn adopt_existing_blocks(&self) -> std::io::Result<()> {
        let bsz = self.cfg.block_size.max(4096) as u64;
        let mut found: Vec<(std::time::SystemTime, u64, PathBuf, u64)> = Vec::new();
        for entry in fs::read_dir(&self.cfg.cache_dir)? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let path = entry.path();
            if name.starts_with(".blk_") && name.ends_with(".tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            let Some(hex) = name
                .strip_prefix("blk_")
                .and_then(|n| n.strip_suffix(".bin"))
            else {
                continue;
            };
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let blk = u64::from_str_radix(hex, 16)
                .ok()
                .filter(|_| hex.len() == 16);
            let expected = blk.and_then(|b| b.checked_mul(bsz)).and_then(|off| {
                (off < self.total_size).then(|| (self.total_size - off).min(bsz) + 32)
            });
            match (blk, expected) {
                (Some(blk), Some(len)) if meta.len() == len => {
                    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                    found.push((mtime, blk, path, len));
                }
                // hors de l'image ou d'une autre taille de bloc: jamais lisible, on libère la place
                _ => {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        // les plus anciens d'abord: ce sont eux que l'éviction prend en premier
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut st = self.state.lock().unwrap();
        for (_, blk, path, len) in found {
            st.entries.insert(blk, (path, len));
            st.order.push_back(blk);
            st.used_bytes += len;
        }
        // aucun bloc n'est épinglé au montage: on peut descendre jusqu'au plafond
        while st.used_bytes > self.cfg.max_bytes {
            let Some(old) = st.order.pop_front() else {
                break;
            };
            if let Some((old_path, sz)) = st.entries.remove(&old) {
                let _ = fs::remove_file(&old_path);
                st.used_bytes = st.used_bytes.saturating_sub(sz);
            }
        }
        st.stats.bytes_cached = st.used_bytes;
        Ok(())
    }

    pub fn stats(&self) -> RemoteCacheStats {
        self.state.lock().unwrap().stats
    }

    pub fn read_at<F>(&self, off: u64, buf: &mut [u8], fetch: F) -> std::io::Result<usize>
    where
        F: FnMut(u64, usize) -> std::io::Result<Vec<u8>>,
    {
        self.read_inner(off, buf, None, fetch)
    }

    /// [`read_at`](Self::read_at), mais chaque bloc doit revenir avant `per_block` : une source
    /// distante qui ne répond pas rend une erreur, elle ne bloque pas le jeu.
    pub fn read_at_bounded<F>(
        &self,
        off: u64,
        buf: &mut [u8],
        per_block: std::time::Duration,
        fetch: F,
    ) -> std::io::Result<usize>
    where
        F: FnMut(u64, usize) -> std::io::Result<Vec<u8>>,
    {
        self.read_inner(off, buf, Some(per_block), fetch)
    }

    fn read_inner<F>(
        &self,
        off: u64,
        buf: &mut [u8],
        per_block: Option<std::time::Duration>,
        mut fetch: F,
    ) -> std::io::Result<usize>
    where
        F: FnMut(u64, usize) -> std::io::Result<Vec<u8>>,
    {
        if off >= self.total_size || buf.is_empty() {
            return Ok(0);
        }
        let want_total = (buf.len() as u64).min(self.total_size - off) as usize;
        let bsz = self.cfg.block_size.max(4096) as u64;
        let mut done = 0usize;
        while done < want_total {
            let start = std::time::Instant::now();
            let at = off + done as u64;
            let blk = at / bsz;
            let blk_off = blk * bsz;
            let blk_len = (self.total_size - blk_off).min(bsz) as usize;
            let data = self.get_or_fetch_block(blk, blk_off, blk_len, &mut fetch)?;
            if let Some(limit) = per_block {
                let took = start.elapsed();
                if took > limit {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("bloc {blk} en {took:?} (limite {limit:?})"),
                    ));
                }
            }
            let from = (at - blk_off) as usize;
            let take = (data.len().saturating_sub(from)).min(want_total - done);
            buf[done..done + take].copy_from_slice(&data[from..from + take]);
            done += take;
        }
        Ok(done)
    }

    fn get_or_fetch_block<F>(
        &self,
        blk: u64,
        blk_off: u64,
        blk_len: usize,
        fetch: &mut F,
    ) -> std::io::Result<Vec<u8>>
    where
        F: FnMut(u64, usize) -> std::io::Result<Vec<u8>>,
    {
        let cached_path = {
            let mut st = self.state.lock().unwrap();
            if let Some((p, _)) = st.entries.get(&blk).cloned() {
                st.stats.hits += 1;
                st.order.retain(|&b| b != blk);
                st.order.push_back(blk);
                Some(p)
            } else {
                None
            }
        };
        if let Some(p) = cached_path {
            // Un bloc est un en-tête de 32 octets (SHA-256 du contenu) suivi des données: un
            // fichier tronqué ou altéré est un raté, jamais un contenu servi au jeu.
            let mut opened = false;
            if let Ok(mut f) = File::open(&p) {
                opened = true;
                let mut head = [0u8; 32];
                let mut out = vec![0u8; blk_len];
                if f.read_exact(&mut head).is_ok()
                    && f.read_exact(&mut out).is_ok()
                    && block_sha(&out) == head
                {
                    return Ok(out);
                }
            }
            // Tronqué, altéré ou disparu : l'entrée sort de l'index ET du compte avant le
            // retéléchargement, sinon un fetch qui échoue laisse une entrée morte comptée.
            let mut st = self.state.lock().unwrap();
            if let Some((_, sz)) = st.entries.remove(&blk) {
                if opened {
                    st.stats.corrupt += 1;
                }
                st.order.retain(|&b| b != blk);
                st.used_bytes = st.used_bytes.saturating_sub(sz);
                st.stats.bytes_cached = st.used_bytes;
                let _ = fs::remove_file(&p);
            }
        }

        let got = fetch(blk_off, blk_len)?;
        if got.len() != blk_len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short remote block",
            ));
        }
        let p = self.block_path(blk);
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self
            .cfg
            .cache_dir
            .join(format!(".blk_{blk:016x}.{}.{seq}.tmp", std::process::id()));
        let written = (|| {
            let mut f = File::create(&tmp)?;
            f.write_all(&block_sha(&got))?;
            f.write_all(&got)?;
            fs::rename(&tmp, &p)
        })();

        let mut st = self.state.lock().unwrap();
        st.stats.misses += 1;
        st.stats.bytes_fetched += blk_len as u64;
        if written.is_err() {
            // disque plein, dossier retiré… : le bloc est servi sans être mis en cache, et
            // aucune entrée ne pointe vers un fichier qui n'existe pas
            let _ = fs::remove_file(&tmp);
            return Ok(got);
        }
        if let std::collections::hash_map::Entry::Vacant(e) = st.entries.entry(blk) {
            let on_disk = fs::metadata(&p)
                .map(|m| m.len())
                .unwrap_or(blk_len as u64 + 32);
            e.insert((p, on_disk));
            st.order.push_back(blk);
            st.used_bytes += on_disk;
            while st.used_bytes > self.cfg.max_bytes && st.order.len() > 1 {
                let Some(old) = st.order.pop_front() else {
                    break;
                };
                if st.pinned.contains(&old) {
                    st.order.push_back(old);
                    // only pinned blocks are left: stop rather than spin or evict them
                    if st.order.iter().all(|b| st.pinned.contains(b)) {
                        break;
                    }
                    continue;
                }
                if let Some((old_path, sz)) = st.entries.remove(&old) {
                    let _ = fs::remove_file(&old_path);
                    st.used_bytes = st.used_bytes.saturating_sub(sz);
                }
            }
            st.stats.bytes_cached = st.used_bytes;
        }
        Ok(got)
    }

    /// Épingle (ou détache) un bloc : un bloc épinglé n'est jamais évincé. Rend `false` quand la
    /// demande aurait dépassé `max_bytes` — on échoue plutôt que d'épingler ce qui ne tient pas.
    pub fn pin(&self, blk: u64, on: bool) -> bool {
        let mut st = self.state.lock().unwrap();
        if on {
            let newly = st.pinned.insert(blk);
            let pinned_bytes: u64 = st
                .pinned
                .iter()
                .map(|b| {
                    st.entries
                        .get(b)
                        .map(|(_, sz)| *sz)
                        // a pinned block that is not cached yet still costs one block when it
                        // lands: counting it 0 let pin() accept far more than max_bytes
                        .unwrap_or(self.cfg.block_size.max(4096) as u64 + 32)
                })
                .sum();
            if pinned_bytes > self.cfg.max_bytes {
                if newly {
                    st.pinned.remove(&blk);
                }
                return false;
            }
            // `order` ne suit que les blocs présents dans `entries` : un pin refusé ou un bloc
            // pas encore téléchargé n'y laisse pas d'entrée fantôme (ni de doublon plus tard)
            if st.entries.contains_key(&blk) {
                st.order.retain(|&b| b != blk);
                st.order.push_back(blk);
            }
        } else {
            st.pinned.remove(&blk);
        }
        true
    }

    fn block_path(&self, blk: u64) -> PathBuf {
        let dir: &Path = &self.cfg.cache_dir;
        dir.join(format!("blk_{blk:016x}.bin"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_hits_and_evicts_past_max_bytes() {
        let dir = std::env::temp_dir().join(format!("ib-rcache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let payload: Vec<u8> = (0..32 * 1024).map(|i| (i & 0xFF) as u8).collect();
        let cache = RemoteRangeCache::new(
            RemoteCacheConfig {
                cache_dir: dir.clone(),
                block_size: 4096,
                max_bytes: 8192,
            },
            payload.len() as u64,
        )
        .unwrap();

        let mut buf = vec![0u8; 4096];
        let mut fetcher = |off: u64, len: usize| -> std::io::Result<Vec<u8>> {
            Ok(payload[off as usize..off as usize + len].to_vec())
        };
        assert_eq!(cache.read_at(0, &mut buf, &mut fetcher).unwrap(), 4096);
        assert_eq!(&buf, &payload[..4096]);
        assert_eq!(cache.read_at(0, &mut buf, &mut fetcher).unwrap(), 4096);
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.stats().misses, 1);

        // Reading blocks 1, 2, 3 forces eviction down to <= 8192 bytes.
        for b in 1..=3u64 {
            assert_eq!(
                cache.read_at(b * 4096, &mut buf, &mut fetcher).unwrap(),
                4096
            );
        }
        assert!(cache.stats().bytes_cached <= 8192);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinning_more_than_the_cap_allows_is_refused_even_before_the_blocks_are_cached() {
        let dir = std::env::temp_dir().join(format!("ib-rcache-pin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = RemoteRangeCache::new(
            RemoteCacheConfig {
                cache_dir: dir.clone(),
                block_size: 4096,
                max_bytes: 8192,
            },
            64 * 4096,
        )
        .unwrap();
        // un bloc épinglé non encore téléchargé coûte 4096 + 32 octets : deux ne tiennent pas dans
        // 8192, et l'ancien compte (0 octet) les acceptait tous les deux
        assert!(cache.pin(0, true));
        assert!(
            !cache.pin(1, true),
            "un deuxième bloc épinglé dépasse max_bytes et doit être refusé"
        );
        // ni le pin refusé, ni le pin d'un bloc absent ne laissent d'entrée fantôme dans `order`
        assert!(cache.state.lock().unwrap().order.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    fn small_cache(
        tag: &str,
        max_bytes: u64,
        total: u64,
        fresh: bool,
    ) -> (PathBuf, RemoteRangeCache) {
        let dir = std::env::temp_dir().join(format!("ib-rcache-{tag}-{}", std::process::id()));
        if fresh {
            let _ = fs::remove_dir_all(&dir);
        }
        let cache = RemoteRangeCache::new(
            RemoteCacheConfig {
                cache_dir: dir.clone(),
                block_size: 4096,
                max_bytes,
            },
            total,
        )
        .unwrap();
        (dir, cache)
    }

    fn payload() -> Vec<u8> {
        (0..16 * 4096).map(|i| (i * 13 % 251) as u8).collect()
    }

    #[test]
    fn blocks_left_by_a_previous_mount_are_reused_and_count_against_the_cap() {
        let data = payload();
        let total = data.len() as u64;
        let fetch_ok = |off: u64, len: usize| -> std::io::Result<Vec<u8>> {
            Ok(data[off as usize..off as usize + len].to_vec())
        };
        let (dir, cache) = small_cache("remount", 64 << 10, total, true);
        let mut buf = vec![0u8; 4096];
        for b in 0..6u64 {
            cache.read_at(b * 4096, &mut buf, fetch_ok).unwrap();
        }
        drop(cache);
        fs::write(dir.join(".blk_0000000000000009.1.2.tmp"), b"half").unwrap();

        // remontage avec un plafond de deux blocs : l'ancien cache est compté puis réduit
        let (dir, cache) = small_cache("remount", 2 * (4096 + 32), total, false);
        let st = cache.stats();
        assert_eq!(st.bytes_cached, 2 * (4096 + 32), "{st:?}");
        let on_disk: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            on_disk.len(),
            2,
            "le disque doit redescendre sous max_bytes: {on_disk:?}"
        );
        assert!(
            on_disk.iter().all(|n| n.starts_with("blk_")),
            "tmp orphelin laissé: {on_disk:?}"
        );
        // un bloc repris est servi sans retéléchargement
        let blk: u64 = u64::from_str_radix(&on_disk[0][4..20], 16).unwrap();
        let no_fetch = |_: u64, _: usize| -> std::io::Result<Vec<u8>> {
            panic!("bloc repris retéléchargé")
        };
        cache.read_at(blk * 4096, &mut buf, no_fetch).unwrap();
        assert_eq!(
            &buf[..],
            &data[blk as usize * 4096..(blk as usize + 1) * 4096]
        );
        assert_eq!(cache.stats().hits, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_block_releases_its_on_disk_size() {
        let data = payload();
        let fetch_ok = |off: u64, len: usize| -> std::io::Result<Vec<u8>> {
            Ok(data[off as usize..off as usize + len].to_vec())
        };
        let (dir, cache) = small_cache("rot-size", 64 << 10, data.len() as u64, true);
        let mut buf = vec![0u8; 4096];
        cache.read_at(0, &mut buf, fetch_ok).unwrap();
        let p = dir.join(format!("blk_{:016x}.bin", 0u64));
        let mut bytes = fs::read(&p).unwrap();
        bytes[100] ^= 0xFF;
        fs::write(&p, &bytes).unwrap();
        cache.read_at(0, &mut buf, fetch_ok).unwrap();
        assert_eq!(cache.stats().corrupt, 1);
        // en-tête compris : retirer seulement blk_len laissait 32 octets fantômes par bloc corrompu
        assert_eq!(cache.stats().bytes_cached, 4096 + 32);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_block_leaves_no_dead_entry_when_the_refetch_fails() {
        let data = payload();
        let fetch_ok = |off: u64, len: usize| -> std::io::Result<Vec<u8>> {
            Ok(data[off as usize..off as usize + len].to_vec())
        };
        let (dir, cache) = small_cache("trunc", 64 << 10, data.len() as u64, true);
        let mut buf = vec![0u8; 4096];
        cache.read_at(0, &mut buf, fetch_ok).unwrap();
        let p = dir.join(format!("blk_{:016x}.bin", 0u64));
        fs::write(&p, b"short").unwrap();
        let fail = |_: u64, _: usize| -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "coupé",
            ))
        };
        assert!(cache.read_at(0, &mut buf, fail).is_err());
        let st = cache.state.lock().unwrap();
        assert!(st.entries.is_empty() && st.order.is_empty(), "entrée morte");
        assert_eq!(st.used_bytes, 0);
        drop(st);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_block_that_cannot_be_renamed_is_served_but_not_indexed() {
        let data = payload();
        let fetch_ok = |off: u64, len: usize| -> std::io::Result<Vec<u8>> {
            Ok(data[off as usize..off as usize + len].to_vec())
        };
        let (dir, cache) = small_cache("rename", 64 << 10, data.len() as u64, true);
        // un dossier à la place du fichier de bloc : le rename échoue
        fs::create_dir_all(dir.join(format!("blk_{:016x}.bin", 0u64)).join("x")).unwrap();
        let mut buf = vec![0u8; 4096];
        assert_eq!(cache.read_at(0, &mut buf, fetch_ok).unwrap(), 4096);
        assert_eq!(&buf[..], &data[..4096]);
        let st = cache.state.lock().unwrap();
        assert!(
            !st.entries.contains_key(&0),
            "entrée vers un fichier jamais écrit"
        );
        assert_eq!(st.used_bytes, 0);
        drop(st);
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
