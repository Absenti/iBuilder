//! `hyperforge-server --root <games> [--name NAME] [--bind 0.0.0.0:0] [--no-mdns] [--no-rendezvous]`
//!
//! Prints the games found, the bound address, then serves until killed. mDNS failures are warnings,
//! not exits: the rendezvous file (or an explicit `host:port` typed on the other device) still
//! works, and the line says which channel is live.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use hc_forge_lan::discovery::{self, DiscoveryOptions, PeerRecord, Source};
use hc_forge_lan::server::DEFAULT_MAX_RANGE;
use hc_forge_lan::{Catalog, Server, ServerOptions};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hyperforge-server: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut root: Option<PathBuf> = None;
    let mut bind: SocketAddr = "0.0.0.0:0".parse()?;
    let mut name = std::env::var("HYPERFORGE_NAME").unwrap_or_else(|_| "hyperforge".to_string());
    let mut use_mdns = true;
    let mut rendezvous: Option<PathBuf> = Some(discovery::rendezvous::default_path());
    let mut verbose = false;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => root = Some(PathBuf::from(next(&args, &mut i)?)),
            "--bind" => bind = next(&args, &mut i)?.parse()?,
            "--name" => name = next(&args, &mut i)?,
            "--no-mdns" => use_mdns = false,
            "--no-rendezvous" => rendezvous = None,
            "--rendezvous" => rendezvous = Some(PathBuf::from(next(&args, &mut i)?)),
            "--shader-forge" | "--air-compile" | "--shader-cache" => {
                return Err(format!(
                    "{} was removed: shaders are compiled on the iPhone only; this server serves games",
                    args[i]
                )
                .into());
            }
            "--verbose" | "-v" => verbose = true,
            "--help" | "-h" => {
                println!(
                    "usage: hyperforge-server --root <games-dir> [--name NAME] [--bind 0.0.0.0:0]\n\
                     \x20      [--no-mdns] [--rendezvous FILE | --no-rendezvous] [--verbose]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument {other:?} (try --help)").into()),
        }
        i += 1;
    }
    let root = root.ok_or("--root <games-dir> is required")?;
    let catalog = Catalog::load(&root)?;

    let opts = ServerOptions {
        server_name: name.clone(),
        verbose,
        ..Default::default()
    };
    let server = Server::bind_with_options(&root, bind, opts)?;
    let addr = server.local_addr();

    println!(
        "hyperforge-server {} (protocol IBFL0001)",
        env!("CARGO_PKG_VERSION")
    );
    println!("games root : {}", catalog.root().display());
    println!(
        "games      : {} (max {} bytes per GET)",
        catalog.games().len(),
        DEFAULT_MAX_RANGE
    );
    for g in catalog.games() {
        println!(
            "  {}  v{:<10} {:>14} bytes  {}  sha256={}",
            g.title_id,
            g.version,
            g.size,
            g.name,
            g.sha256
                .map(hc_forge_lan::hex)
                .unwrap_or_else(|| "-".into())
        );
    }
    println!("listening  : {addr}");

    let advertise_ip = if addr.ip().is_unspecified() {
        discovery::local_ipv4().unwrap_or_else(|| {
            eprintln!("warning: no LAN IPv4 route; advertising 127.0.0.1 (same machine only)");
            std::net::Ipv4Addr::LOCALHOST
        })
    } else {
        match addr.ip() {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => {
                eprintln!("warning: advertising an IPv4 A record only; bind an IPv4 address");
                std::net::Ipv4Addr::LOCALHOST
            }
        }
    };
    let advert_addr = SocketAddr::new(IpAddr::V4(advertise_ip), addr.port());
    let record = PeerRecord {
        name: name.clone(),
        addr: advert_addr,
        version: env!("CARGO_PKG_VERSION").to_string(),
        caps: hc_forge_lan::CAPS,
        source: Source::Mdns,
    };
    let discovery_opts = DiscoveryOptions {
        mdns: use_mdns,
        rendezvous,
        rendezvous_max_age: Duration::from_secs(discovery::rendezvous::DEFAULT_MAX_AGE_SECS),
    };
    match discovery::advertise(record, &discovery_opts) {
        Ok(adv) => {
            let channels = match (adv.mdns_active(), discovery_opts.rendezvous.is_some()) {
                (true, true) => "mdns + rendezvous file",
                (true, false) => "mdns",
                (false, true) => "rendezvous file only",
                (false, false) => "none",
            };
            println!(
                "advertised : {} at {} via {channels}",
                adv.record().name,
                adv.record().addr,
            );
            if adv.mdns_active() {
                println!(
                    "bonjour    : {}.{}",
                    adv.record().name,
                    discovery::mdns::SERVICE
                );
            }
            if let Some(p) = &discovery_opts.rendezvous {
                println!(
                    "rendezvous : {} (local file, NOT cross-device Bonjour)",
                    p.display()
                );
            }
            for w in adv.warnings() {
                eprintln!("warning: {w}");
            }
            println!();
            println!(
                "from another device: hyperforge-client list {}:{}",
                advertise_ip,
                addr.port()
            );
            server.serve()?;
        }
        Err(e) => {
            // Discovery is a convenience: without it the printed address still serves.
            eprintln!("warning: discovery disabled ({e}); use the address above");
            server.serve()?;
        }
    }
    Ok(())
}

fn next(args: &[String], i: &mut usize) -> Result<String, Box<dyn std::error::Error>> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| "missing value after option".into())
}
