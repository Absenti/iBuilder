//! Rendezvous file: a deliberately dumb fallback when multicast DNS is unavailable.
//!
//! One TSV line per peer: `name<TAB>ip<TAB>port<TAB>version<TAB>caps<TAB>unix_time`. Advertising
//! rewrites the file atomically (temp + rename); browsing drops lines older than the max age.
//!
//! **This is not Bonjour and does not cross devices.** It is a local file, useful for tests, CI, a
//! single Mac running several builds, or a shared folder the user explicitly synchronizes. Two
//! devices on the same Wi-Fi do *not* discover each other through it; for that, mDNS must work (or
//! the user types `host:port`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{PeerRecord, Source};

const HEADER: &str = "# hyperforge rendezvous v1";
/// A peer older than this is stale (mDNS announces every 60 s; a crashed advertiser stops).
pub const DEFAULT_MAX_AGE_SECS: u64 = 600;

/// `$HYPERFORGE_RENDEZVOUS`, else `$HOME/.hyperforge/peers.tsv`.
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HYPERFORGE_RENDEZVOUS").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    match std::env::var_os("HOME").filter(|p| !p.is_empty()) {
        Some(h) => PathBuf::from(h).join(".hyperforge").join("peers.tsv"),
        None => PathBuf::from(".hyperforge-peers.tsv"),
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static RMW_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Publishes / refreshes one entry. Other fresh entries are kept; our own old entry is replaced.
pub fn publish(path: &Path, record: &PeerRecord) -> io::Result<()> {
    let _guard = RMW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_secs();
    let name = clean(&record.name);
    let mut entries = read_entries(path)?;
    entries.retain(|e| !(e.name == name && e.addr == record.addr));
    entries.push(Entry::from_record(record, now));
    entries.sort_by(|a, b| a.name.cmp(&b.name).then(a.addr.cmp(&b.addr)));
    write_entries(path, &entries)
}

/// Removes our entry (called when an [`super::Advertiser`] is dropped).
pub fn withdraw(path: &Path, record: &PeerRecord) -> io::Result<()> {
    let _guard = RMW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !path.is_file() {
        return Ok(());
    }
    let mut entries = read_entries(path)?;
    let before = entries.len();
    let name = clean(&record.name);
    entries.retain(|e| !(e.name == name && e.addr == record.addr));
    if entries.len() != before {
        write_entries(path, &entries)?;
    }
    Ok(())
}

/// Fresh peers only. A missing file is empty, not an error: the fallback is optional.
pub fn browse(path: &Path, max_age_secs: u64) -> io::Result<Vec<PeerRecord>> {
    let now = now_secs();
    let mut out = Vec::new();
    for e in read_entries(path)? {
        if now.saturating_sub(e.updated) > max_age_secs {
            continue;
        }
        out.push(e.into_record());
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.addr.cmp(&b.addr))
    });
    Ok(out)
}

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    addr: SocketAddr,
    version: String,
    caps: u32,
    updated: u64,
}

impl Entry {
    fn from_record(r: &PeerRecord, now: u64) -> Entry {
        Entry {
            name: clean(&r.name),
            addr: r.addr,
            version: clean(&r.version),
            caps: r.caps,
            updated: now,
        }
    }

    fn into_record(self) -> PeerRecord {
        PeerRecord {
            name: self.name,
            addr: self.addr,
            version: self.version,
            caps: self.caps,
            source: Source::Rendezvous,
        }
    }

    fn line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            self.name,
            self.addr.ip(),
            self.addr.port(),
            self.version,
            self.caps,
            self.updated
        )
    }
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

fn read_entries(path: &Path) -> io::Result<Vec<Entry>> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    let mut seen = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 6 {
            continue;
        }
        let (Ok(ip), Ok(port), Ok(caps), Ok(updated)) = (
            f[1].parse::<IpAddr>(),
            f[2].parse::<u16>(),
            f[4].parse::<u32>(),
            f[5].parse::<u64>(),
        ) else {
            continue;
        };
        let entry = Entry {
            name: f[0].to_string(),
            addr: SocketAddr::new(ip, port),
            version: f[3].to_string(),
            caps,
            updated,
        };
        // last line for the same name+address wins
        seen.insert((entry.name.clone(), entry.addr), entry);
    }
    out.extend(seen.into_values());
    Ok(out)
}

fn write_entries(path: &Path, entries: &[Entry]) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let mut text = String::from(HEADER);
    text.push('\n');
    for e in entries {
        text.push_str(&e.line());
        text.push('\n');
    }
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    fs::write(&tmp, text)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, port: u16) -> PeerRecord {
        PeerRecord {
            name: name.into(),
            addr: SocketAddr::from(([10, 0, 0, 5], port)),
            version: "1.0".into(),
            caps: 7,
            source: Source::Rendezvous,
        }
    }

    #[test]
    fn publish_browse_withdraw_round_trip() {
        let p = std::env::temp_dir().join(format!("hc-forge-lan-rdv-{}.tsv", std::process::id()));
        let _ = fs::remove_file(&p);
        publish(&p, &record("Mac\tOne", 4000)).unwrap();
        publish(&p, &record("Phone", 4001)).unwrap();
        let got = browse(&p, DEFAULT_MAX_AGE_SECS).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "Mac One", "tabs in a name are flattened");
        assert_eq!(got[0].source, Source::Rendezvous);
        withdraw(&p, &record("Mac\tOne", 4000)).unwrap();
        assert_eq!(browse(&p, DEFAULT_MAX_AGE_SECS).unwrap().len(), 1);
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn stale_and_garbage_lines_are_dropped() {
        let p =
            std::env::temp_dir().join(format!("hc-forge-lan-rdv-stale-{}.tsv", std::process::id()));
        fs::write(
            &p,
            format!(
                "{HEADER}\nold\t10.0.0.1\t1\t0.1\t7\t1\ngarbage\nnew\t10.0.0.2\t2\t0.1\t7\t{}\n",
                now_secs()
            ),
        )
        .unwrap();
        let got = browse(&p, DEFAULT_MAX_AGE_SECS).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].addr.port(), 2);
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_missing_file_browses_empty() {
        let p = std::env::temp_dir().join("hc-forge-lan-does-not-exist-xyz.tsv");
        assert!(browse(&p, DEFAULT_MAX_AGE_SECS).unwrap().is_empty());
    }
}
