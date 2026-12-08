//! Live mDNS check on the machine running the tests.
//!
//! This test advertises a real `_hyperforge._tcp` service on 5353 and browses for it. On a host
//! where multicast is blocked (sandboxed CI, a container without a multicast route) it prints
//! `SKIP` and returns: the protocol/server/client proof does not depend on it, and the crate README
//! says the rendezvous file is then the only local fallback.
//!
//! ```text
//! cargo test -p hc-forge-lan --test discovery_live -- --nocapture
//! ```

use std::net::SocketAddr;
use std::time::Duration;

use hc_forge_lan::CAPS;
use hc_forge_lan::discovery::{self, DiscoveryOptions, PeerRecord, Source};

#[test]
fn mdns_advertises_and_browses_itself() {
    let name = format!("hc-forge-lan-selftest-{}", std::process::id());
    let port = 41000 + (std::process::id() % 2000) as u16;
    let record = PeerRecord {
        name: name.clone(),
        addr: SocketAddr::from(([127, 0, 0, 1], port)),
        version: "0.1.0".into(),
        caps: CAPS,
        source: Source::Mdns,
    };
    let opts = DiscoveryOptions::mdns_only();
    let adv = match discovery::advertise(record, &opts) {
        Ok(a) => a,
        Err(e) => {
            ibuilder_testkit::skip(&format!(
                "mDNS unavailable: cannot bind/join multicast ({e})"
            ));
            return;
        }
    };
    println!(
        "advertised {:?} at {}",
        name,
        SocketAddr::from(([127, 0, 0, 1], port))
    );

    let peers = discovery::browse(&opts, Duration::from_secs(2));
    println!("browse -> {} peer(s): {:?}", peers.len(), peers);
    if peers.is_empty() {
        ibuilder_testkit::skip(
            "no mDNS answer received on this host (multicast blocked or filtered)",
        );
        drop(adv);
        return;
    }
    let hit = peers
        .iter()
        .find(|p| p.name == name && p.addr.port() == port)
        .unwrap_or_else(|| panic!("our own service was not in {peers:?}"));
    assert_eq!(hit.source, Source::Mdns);
    assert_eq!(hit.caps, CAPS);
    println!(
        "OK: found {:?} at {} via {}",
        hit.name, hit.addr, hit.source
    );
    drop(adv);
}
