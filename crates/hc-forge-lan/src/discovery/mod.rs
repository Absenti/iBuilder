//! Discovery of HyperForge peers.
//!
//! Two mechanisms, deliberately separated and labelled:
//!
//! * [`mdns`] — real multicast DNS / DNS-SD on `_hyperforge._tcp.local.` (PTR + SRV + TXT + A).
//!   This is what a Bonjour browser can see, subject to the subset documented in that module and
//!   in the crate README.
//! * [`rendezvous`] — a local TSV file, **not Bonjour**, same machine only. It exists because
//!   multicast is often unavailable (sandboxed CI, an iOS build without the multicast
//!   entitlement); it is never presented as device discovery.
//!
//! [`advertise`] publishes through both when available, [`browse`] merges the results and marks
//! every peer with [`Source`] so a caller can say where it came from.

pub mod mdns;
pub mod rendezvous;

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::time::Duration;

/// Where a peer was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Real mDNS/DNS-SD answer.
    Mdns,
    /// The local rendezvous file (same machine only; not Bonjour).
    Rendezvous,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Mdns => f.write_str("mdns"),
            Source::Rendezvous => f.write_str("rendezvous-file"),
        }
    }
}

/// One reachable HyperForge server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRecord {
    pub name: String,
    pub addr: SocketAddr,
    pub version: String,
    pub caps: u32,
    pub source: Source,
}

#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    /// Advertise / browse mDNS. On by default; failures fall back, they do not abort.
    pub mdns: bool,
    /// Rendezvous file path; `None` disables the fallback.
    pub rendezvous: Option<PathBuf>,
    /// Freshness window for rendezvous entries.
    pub rendezvous_max_age: Duration,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        DiscoveryOptions {
            mdns: true,
            rendezvous: Some(rendezvous::default_path()),
            rendezvous_max_age: Duration::from_secs(rendezvous::DEFAULT_MAX_AGE_SECS),
        }
    }
}

impl DiscoveryOptions {
    /// Only mDNS (no local file).
    pub fn mdns_only() -> DiscoveryOptions {
        DiscoveryOptions {
            mdns: true,
            rendezvous: None,
            ..Default::default()
        }
    }

    /// Only the rendezvous file (deterministic tests, no multicast).
    pub fn rendezvous_only(path: impl Into<PathBuf>) -> DiscoveryOptions {
        DiscoveryOptions {
            mdns: false,
            rendezvous: Some(path.into()),
            ..Default::default()
        }
    }
}

/// A live advertisement. Dropping it stops the mDNS responder (with a TTL-0 goodbye) and removes
/// the rendezvous line.
#[derive(Debug)]
pub struct Advertiser {
    record: PeerRecord,
    mdns: Option<mdns::Responder>,
    rendezvous: Option<PathBuf>,
    warnings: Vec<String>,
}

impl Advertiser {
    pub fn record(&self) -> &PeerRecord {
        &self.record
    }

    /// True when the mDNS responder bound `5353` and the advertisement is actually on the wire.
    pub fn mdns_active(&self) -> bool {
        self.mdns.is_some()
    }

    /// Non-fatal discovery problems (for example mDNS unavailable, file not writable), for the CLI
    /// to print instead of pretending both channels worked.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        if let Some(p) = &self.rendezvous {
            let _ = rendezvous::withdraw(p, &self.record);
        }
        // `self.mdns` drops after this body and joins its thread.
    }
}

/// Publishes `record` through mDNS and/or the rendezvous file. Fails only when every enabled
/// channel failed, so a machine without multicast still works through the file.
pub fn advertise(record: PeerRecord, opts: &DiscoveryOptions) -> io::Result<Advertiser> {
    let mut warnings = Vec::new();
    let mut any = false;

    let responder = if opts.mdns {
        match mdns::Responder::start(record.clone()) {
            Ok(r) => {
                any = true;
                Some(r)
            }
            Err(e) => {
                warnings.push(format!(
                    "mDNS unavailable ({e}); not advertising via Bonjour"
                ));
                None
            }
        }
    } else {
        None
    };

    let rendezvous_path = if let Some(p) = &opts.rendezvous {
        match rendezvous::publish(p, &record) {
            Ok(()) => {
                any = true;
                Some(p.clone())
            }
            Err(e) => {
                warnings.push(format!("rendezvous file {}: {e}", p.display()));
                None
            }
        }
    } else {
        None
    };

    if !any {
        return Err(io::Error::other(format!(
            "no discovery channel available: {}",
            if warnings.is_empty() {
                "all disabled".to_string()
            } else {
                warnings.join("; ")
            }
        )));
    }
    Ok(Advertiser {
        record,
        mdns: responder,
        rendezvous: rendezvous_path,
        warnings,
    })
}

/// One-shot browse. Waits `timeout` for mDNS answers, then merges the rendezvous file. A peer seen
/// on both channels is returned once, as [`Source::Mdns`].
pub fn browse(opts: &DiscoveryOptions, timeout: Duration) -> Vec<PeerRecord> {
    let mut found: Vec<PeerRecord> = Vec::new();
    if opts.mdns {
        found = mdns::browse(timeout);
    }
    if let Some(p) = &opts.rendezvous
        && let Ok(v) = rendezvous::browse(p, opts.rendezvous_max_age.as_secs())
    {
        found.extend(v);
    }
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|p| seen.insert(p.addr));
    found
}

/// The LAN IPv4 address of this machine, learned without `unsafe` (connect a UDP socket: no packet
/// is sent, the kernel just picks the interface). `None` when there is no route.
pub fn local_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendezvous_only_advertise_and_browse() {
        let p = std::env::temp_dir().join(format!("hc-forge-lan-disc-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let opts = DiscoveryOptions::rendezvous_only(&p);
        let rec = PeerRecord {
            name: "Unit Mac".into(),
            addr: SocketAddr::from(([192, 168, 0, 9], 40123)),
            version: "0.1.0".into(),
            caps: 7,
            source: Source::Rendezvous,
        };
        let adv = advertise(rec.clone(), &opts).unwrap();
        assert!(adv.warnings().is_empty());
        let got = browse(&opts, Duration::from_millis(10));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "Unit Mac");
        assert_eq!(got[0].source, Source::Rendezvous);
        drop(adv);
        assert!(browse(&opts, Duration::from_millis(10)).is_empty());
        let _ = std::fs::remove_file(&p);
    }
}
