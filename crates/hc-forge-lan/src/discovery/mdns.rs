//! A minimal, self-contained mDNS / DNS-SD implementation for `_hyperforge._tcp`.
//!
//! This speaks the real wire protocol (RFC 6762 / RFC 6763 subset): PTR, SRV, TXT and A records in
//! multicast DNS packets on `224.0.0.251:5353`, unsolicited announcements, and one-shot queries.
//! A responder advertises `<name>._hyperforge._tcp.local.` with a TXT record (`name`, `version`,
//! `caps`, `proto`) and an A record for its LAN address; a browser sends a PTR question with the
//! unicast-response bit and collects the answers.
//!
//! It is **not** a full Bonjour stack. It does not implement probing / conflict resolution, IPv6
//! AAAA records, known-answer suppression, sleep proxy, or reliable goodbye on `SIGKILL`. Those
//! limits are stated in the crate README; when multicast is unavailable (sandboxed CI, an iOS
//! build without the multicast entitlement) the rendezvous file is the documented fallback, and it
//! is **not** Bonjour.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use super::{PeerRecord, Source};

pub const SERVICE: &str = "_hyperforge._tcp.local.";
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
const TTL: u32 = 120;
const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const CLASS_UNICAST: u16 = 0x8000;

/// Advertises one peer. Dropping it stops the thread and sends a TTL-0 goodbye (best effort).
#[derive(Debug)]
pub struct Responder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Responder {
    pub fn start(record: PeerRecord) -> io::Result<Responder> {
        let socket = bind_responder_socket()?;
        let records = Records::new(&record);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("hyperforge-mdns-responder".into())
            .spawn(move || responder_loop(socket, records, flag))?;
        Ok(Responder {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn bind_responder_socket() -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    {
        // mDNSResponder already owns 5353; sharing it is the point of REUSEPORT. Some sandboxes
        // refuse it, and a plain REUSEADDR bind can still succeed, so the failure is not fatal.
        let _ = s.set_reuse_port(true);
    }
    s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT)).into())?;
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    s.set_multicast_loop_v4(true)?;
    s.set_nonblocking(true)?;
    Ok(s.into())
}

fn responder_loop(socket: UdpSocket, records: Records, stop: Arc<AtomicBool>) {
    let mut last_announce = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    let mut buf = [0u8; 9000];
    loop {
        if stop.load(Ordering::SeqCst) {
            let goodbye = records.response(0, 0);
            let _ = socket.send_to(&goodbye, (GROUP, MDNS_PORT));
            let _ = socket.send_to(&goodbye, (GROUP, MDNS_PORT));
            return;
        }
        if last_announce.elapsed() >= Duration::from_secs(60) {
            let announcement = records.response(0, TTL);
            let _ = socket.send_to(&announcement, (GROUP, MDNS_PORT));
            last_announce = Instant::now();
        }
        match socket.recv_from(&mut buf) {
            Ok((n, from)) if n > 0 => {
                let Ok(packet) = parse_packet(&buf[..n]) else {
                    continue;
                };
                if packet.is_query() && packet.questions.iter().any(|q| records.answers_question(q))
                {
                    let unicast = packet.questions.iter().any(|q| q.unicast_response);
                    let response = records.response(packet.id, TTL);
                    let dest = if unicast {
                        from
                    } else {
                        SocketAddr::from((GROUP, MDNS_PORT))
                    };
                    let _ = socket.send_to(&response, dest);
                }
            }
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                thread::sleep(Duration::from_millis(20))
            }
            Err(_) => {
                // Transient Wi-Fi / interface flaps can surface as EHOSTUNREACH / ENETDOWN:
                // back off briefly and stay alive until `stop` is signalled.
                thread::sleep(Duration::from_millis(100))
            }
        }
    }
}

/// One-shot browse: sends a PTR question and collects answers until `timeout`. Returns an empty
/// vector when multicast is unavailable — callers merge the rendezvous fallback and say so.
pub fn browse(timeout: Duration) -> Vec<PeerRecord> {
    let socket = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    socket
        .join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)
        .ok();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok();

    let query = encode_query(next_id(), SERVICE, TYPE_PTR, true);
    let _ = socket.send_to(&query, (GROUP, MDNS_PORT));

    let deadline = Instant::now() + timeout;
    let mut partial: BTreeMap<String, PartialPeer> = BTreeMap::new();
    let mut a_records: BTreeMap<String, Ipv4Addr> = BTreeMap::new();
    let mut buf = [0u8; 9000];
    let mut refreshed = false;
    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((n, _)) if n > 0 => {
                let Ok(packet) = parse_packet(&buf[..n]) else {
                    continue;
                };
                collect(&packet, &mut partial, &mut a_records);
            }
            Ok(_) => {}
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
            }
            Err(_) => break,
        }
        // Give slow responders a second chance once, halfway through the window.
        if !refreshed && deadline.saturating_duration_since(Instant::now()) < timeout / 2 {
            let _ = socket.send_to(
                &encode_query(next_id(), SERVICE, TYPE_PTR, true),
                (GROUP, MDNS_PORT),
            );
            refreshed = true;
        }
    }

    let mut out = Vec::new();
    for (instance, p) in partial {
        let Some(port) = p.port else { continue };
        let Some(target) = p.target.clone() else {
            continue;
        };
        let Some(ip) = a_records.get(&target).copied() else {
            continue;
        };
        let name = p
            .name
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| instance.split('.').next().unwrap_or(&instance).to_string());
        out.push(PeerRecord {
            name,
            addr: SocketAddr::from((ip, port)),
            version: p.version.unwrap_or_default(),
            caps: p.caps,
            source: Source::Mdns,
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.addr.cmp(&b.addr))
    });
    out
}

#[derive(Debug, Default)]
struct PartialPeer {
    port: Option<u16>,
    target: Option<String>,
    name: Option<String>,
    version: Option<String>,
    caps: u32,
}

fn collect(
    packet: &Packet,
    partial: &mut BTreeMap<String, PartialPeer>,
    a_records: &mut BTreeMap<String, Ipv4Addr>,
) {
    for r in &packet.records {
        let key = lower(&r.name);
        if r.ttl == 0 {
            match &r.rdata {
                RData::Ptr(target) if name_eq(&r.name, SERVICE) => {
                    partial.remove(&lower(target));
                }
                RData::Srv { .. } | RData::Txt(_) => {
                    partial.remove(&key);
                }
                RData::A(_) => {
                    a_records.remove(&key);
                }
                RData::Ptr(_) | RData::Other => {}
            }
            continue;
        }
        match &r.rdata {
            RData::Ptr(target) => {
                if name_eq(&r.name, SERVICE) {
                    partial.entry(lower(target)).or_default();
                }
            }
            RData::Srv { port, target } => {
                let p = partial.entry(key).or_default();
                p.port = Some(*port);
                p.target = Some(lower(target));
            }
            RData::Txt(txt) => {
                let p = partial.entry(key).or_default();
                for (k, v) in txt {
                    match k.as_str() {
                        "name" => p.name = Some(v.clone()),
                        "version" => p.version = Some(v.clone()),
                        "caps" => p.caps = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            RData::A(ip) => {
                a_records.insert(key, *ip);
            }
            RData::Other => {}
        }
    }
}

// -------------------------------------------------------------------------------------------
// Records
// -------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Records {
    instance: String,
    host: String,
    port: u16,
    ip: Ipv4Addr,
    txt: Vec<(String, String)>,
}

impl Records {
    fn new(record: &PeerRecord) -> Records {
        let label = sanitize_label(&record.name);
        let instance = format!("{label}.{SERVICE}");
        let host = format!("{label}-{}.local.", record.addr.port());
        let ip = match record.addr.ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => Ipv4Addr::LOCALHOST,
        };
        Records {
            instance,
            host,
            port: record.addr.port(),
            ip,
            txt: vec![
                ("name".into(), record.name.clone()),
                ("version".into(), record.version.clone()),
                ("caps".into(), record.caps.to_string()),
                ("proto".into(), "IBFL0001".into()),
            ],
        }
    }

    fn answers_question(&self, q: &Question) -> bool {
        let any = q.qtype == TYPE_ANY;
        if name_eq(&q.name, SERVICE) && (q.qtype == TYPE_PTR || any) {
            return true;
        }
        if name_eq(&q.name, &self.instance) && ((q.qtype == TYPE_SRV || q.qtype == TYPE_TXT) || any)
        {
            return true;
        }
        if name_eq(&q.name, &self.host) && (q.qtype == TYPE_A || any) {
            return true;
        }
        false
    }

    fn response(&self, id: u16, ttl: u32) -> Vec<u8> {
        let mut answers = Vec::new();
        answers.push(Answer {
            name: SERVICE.to_string(),
            rtype: TYPE_PTR,
            class: CLASS_IN,
            ttl,
            rdata: encode_name(&self.instance),
        });
        let mut srv = Vec::new();
        srv.extend_from_slice(&0u16.to_le_bytes()); // priority
        srv.extend_from_slice(&0u16.to_le_bytes()); // weight
        srv.extend_from_slice(&self.port.to_be_bytes()); // SRV port is network order
        srv.extend_from_slice(&encode_name(&self.host));
        answers.push(Answer {
            name: self.instance.clone(),
            rtype: TYPE_SRV,
            class: CLASS_IN | CLASS_UNICAST,
            ttl,
            rdata: srv,
        });
        answers.push(Answer {
            name: self.instance.clone(),
            rtype: TYPE_TXT,
            class: CLASS_IN | CLASS_UNICAST,
            ttl,
            rdata: encode_txt(&self.txt),
        });
        answers.push(Answer {
            name: self.host.clone(),
            rtype: TYPE_A,
            class: CLASS_IN | CLASS_UNICAST,
            ttl,
            rdata: self.ip.octets().to_vec(),
        });
        encode_response(id, &answers)
    }
}

#[derive(Debug, Clone)]
struct Answer {
    name: String,
    rtype: u16,
    class: u16,
    ttl: u32,
    rdata: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Question {
    name: String,
    qtype: u16,
    unicast_response: bool,
}

#[derive(Debug, Clone)]
struct Packet {
    id: u16,
    flags: u16,
    questions: Vec<Question>,
    records: Vec<Record>,
}

impl Packet {
    fn is_query(&self) -> bool {
        self.flags & 0x8000 == 0
    }
}

#[derive(Debug, Clone)]
struct Record {
    name: String,
    #[allow(dead_code)]
    ttl: u32,
    rdata: RData,
}

#[derive(Debug, Clone)]
enum RData {
    Ptr(String),
    Srv { port: u16, target: String },
    Txt(Vec<(String, String)>),
    A(Ipv4Addr),
    Other,
}

// -------------------------------------------------------------------------------------------
// Wire encoding
// -------------------------------------------------------------------------------------------

fn encode_query(id: u16, name: &str, qtype: u16, unicast: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // standard query
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    encode_name_into(&mut out, name);
    out.extend_from_slice(&qtype.to_be_bytes());
    let class = CLASS_IN | if unicast { CLASS_UNICAST } else { 0 };
    out.extend_from_slice(&class.to_be_bytes());
    out
}

fn encode_response(id: u16, answers: &[Answer]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x8400u16.to_be_bytes()); // QR + authoritative
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    for a in answers {
        encode_name_into(&mut out, &a.name);
        out.extend_from_slice(&a.rtype.to_be_bytes());
        out.extend_from_slice(&a.class.to_be_bytes());
        out.extend_from_slice(&a.ttl.to_be_bytes());
        out.extend_from_slice(&(a.rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(&a.rdata);
    }
    out
}

fn encode_name(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    encode_name_into(&mut out, name);
    out
}

fn encode_name_into(out: &mut Vec<u8>, name: &str) {
    let trimmed = name.trim_end_matches('.');
    if !trimmed.is_empty() {
        for label in trimmed.split('.') {
            let b = label.as_bytes();
            let b = &b[..b.len().min(63)];
            out.push(b.len() as u8);
            out.extend_from_slice(b);
        }
    }
    out.push(0);
}

fn encode_txt(txt: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in txt {
        let mut s = format!("{k}={v}").into_bytes();
        s.truncate(255);
        out.push(s.len() as u8);
        out.extend_from_slice(&s);
    }
    if out.is_empty() {
        out.push(0);
    }
    out
}

fn sanitize_label(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    if s.is_empty() {
        s.push_str("hyperforge");
    }
    s
}

fn next_id() -> u16 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    ((nanos ^ std::process::id()) & 0xFFFF) as u16
}

fn lower(s: &str) -> String {
    s.trim_end_matches('.').to_ascii_lowercase()
}

fn name_eq(a: &str, b: &str) -> bool {
    lower(a) == lower(b)
}

// -------------------------------------------------------------------------------------------
// Wire parsing
// -------------------------------------------------------------------------------------------

fn parse_packet(buf: &[u8]) -> Result<Packet, String> {
    if buf.len() < 12 {
        return Err("packet shorter than the DNS header".into());
    }
    let id = u16::from_be_bytes([buf[0], buf[1]]);
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    let qd = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let an = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    let ns = u16::from_be_bytes([buf[8], buf[9]]) as usize;
    let ar = u16::from_be_bytes([buf[10], buf[11]]) as usize;
    let mut pos = 12;
    if qd > 64 || an + ns + ar > 256 {
        return Err("implausible record count".into());
    }
    let mut questions = Vec::with_capacity(qd);
    for _ in 0..qd {
        let name = read_name(buf, &mut pos)?;
        let qtype = be16(buf, &mut pos)?;
        let qclass = be16(buf, &mut pos)?;
        questions.push(Question {
            name,
            qtype,
            unicast_response: qclass & CLASS_UNICAST != 0,
        });
    }
    let mut records = Vec::with_capacity(an + ns + ar);
    for _ in 0..(an + ns + ar) {
        let name = read_name(buf, &mut pos)?;
        let rtype = be16(buf, &mut pos)?;
        let _class = be16(buf, &mut pos)?;
        let ttl = be32(buf, &mut pos)?;
        let rdlen = be16(buf, &mut pos)? as usize;
        let start = pos;
        let end = start.checked_add(rdlen).ok_or("rdlength overflow")?;
        if end > buf.len() {
            return Err("rdata past the packet".into());
        }
        let rdata = match rtype {
            TYPE_PTR => RData::Ptr(read_name(buf, &mut pos)?),
            TYPE_SRV => {
                let _prio = be16(buf, &mut pos)?;
                let _weight = be16(buf, &mut pos)?;
                let port = be16(buf, &mut pos)?;
                let target = read_name(buf, &mut pos)?;
                RData::Srv { port, target }
            }
            TYPE_TXT => {
                let mut pairs = Vec::new();
                let mut p = start;
                while p < end {
                    let n = buf[p] as usize;
                    p += 1;
                    if p + n > end {
                        return Err("TXT string past its rdata".into());
                    }
                    let s = String::from_utf8_lossy(&buf[p..p + n]).into_owned();
                    p += n;
                    match s.split_once('=') {
                        Some((k, v)) => pairs.push((k.to_string(), v.to_string())),
                        None => pairs.push((s, String::new())),
                    }
                }
                RData::Txt(pairs)
            }
            TYPE_A if rdlen == 4 => RData::A(Ipv4Addr::new(
                buf[start],
                buf[start + 1],
                buf[start + 2],
                buf[start + 3],
            )),
            _ => RData::Other,
        };
        pos = end;
        records.push(Record { name, ttl, rdata });
    }
    Ok(Packet {
        id,
        flags,
        questions,
        records,
    })
}

fn be16(buf: &[u8], pos: &mut usize) -> Result<u16, String> {
    if *pos + 2 > buf.len() {
        return Err("truncated u16".into());
    }
    let v = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn be32(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > buf.len() {
        return Err("truncated u32".into());
    }
    let v = u32::from_be_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(v)
}

/// Reads a (possibly compressed) DNS name. Compression pointers are followed with a hop cap, so a
/// malicious packet cannot loop forever.
fn read_name(buf: &[u8], pos: &mut usize) -> Result<String, String> {
    let mut labels: Vec<String> = Vec::new();
    let mut p = *pos;
    let mut end: Option<usize> = None;
    let mut hops = 0;
    loop {
        let len = *buf.get(p).ok_or("name past the packet")?;
        if len == 0 {
            p += 1;
            if end.is_none() {
                *pos = p;
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            let b2 = *buf.get(p + 1).ok_or("truncated compression pointer")?;
            let target = (((len & 0x3F) as usize) << 8) | b2 as usize;
            if end.is_none() {
                end = Some(p + 2);
            }
            if target >= buf.len() {
                return Err("compression pointer past the packet".into());
            }
            p = target;
            hops += 1;
            if hops > 32 {
                return Err("compression pointer loop".into());
            }
            continue;
        }
        if len & 0xC0 != 0 {
            return Err("unsupported label type".into());
        }
        let n = len as usize;
        let start = p + 1;
        let stop = start + n;
        if stop > buf.len() {
            return Err("label past the packet".into());
        }
        labels.push(String::from_utf8_lossy(&buf[start..stop]).into_owned());
        p = stop;
    }
    if let Some(e) = end {
        *pos = e;
    }
    Ok(labels.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> PeerRecord {
        PeerRecord {
            name: "MacBook Pro".into(),
            addr: SocketAddr::from(([192, 168, 1, 20], 51234)),
            version: "0.1.0".into(),
            caps: 7,
            source: Source::Mdns,
        }
    }

    #[test]
    fn query_round_trips() {
        let q = encode_query(0x1234, SERVICE, TYPE_PTR, true);
        let p = parse_packet(&q).unwrap();
        assert_eq!(p.id, 0x1234);
        assert!(p.is_query());
        assert_eq!(p.questions.len(), 1);
        assert_eq!(p.questions[0].name, "_hyperforge._tcp.local");
        assert_eq!(p.questions[0].qtype, TYPE_PTR);
        assert!(p.questions[0].unicast_response);
    }

    #[test]
    fn response_carries_ptr_srv_txt_a_and_round_trips() {
        let records = Records::new(&sample_record());
        let bytes = records.response(0, TTL);
        let p = parse_packet(&bytes).unwrap();
        assert!(!p.is_query());
        assert_eq!(p.records.len(), 4);

        let ptr = p
            .records
            .iter()
            .find(|r| matches!(r.rdata, RData::Ptr(_)))
            .unwrap();
        assert_eq!(ptr.name, "_hyperforge._tcp.local");
        let RData::Ptr(target) = &ptr.rdata else {
            panic!()
        };
        assert_eq!(target, "MacBook-Pro._hyperforge._tcp.local");

        let srv = p
            .records
            .iter()
            .find(|r| matches!(r.rdata, RData::Srv { .. }))
            .unwrap();
        let RData::Srv { port, target } = &srv.rdata else {
            panic!()
        };
        assert_eq!(*port, 51234);
        assert_eq!(target, "MacBook-Pro-51234.local");

        let txt = p
            .records
            .iter()
            .find(|r| matches!(r.rdata, RData::Txt(_)))
            .unwrap();
        let RData::Txt(pairs) = &txt.rdata else {
            panic!()
        };
        assert!(pairs.iter().any(|(k, v)| k == "name" && v == "MacBook Pro"));
        assert!(pairs.iter().any(|(k, v)| k == "caps" && v == "7"));

        let a = p
            .records
            .iter()
            .find(|r| matches!(r.rdata, RData::A(_)))
            .unwrap();
        assert!(matches!(a.rdata, RData::A(ip) if ip == Ipv4Addr::new(192, 168, 1, 20)));
    }

    #[test]
    fn browse_collects_a_response_packet() {
        let records = Records::new(&sample_record());
        let bytes = records.response(0, TTL);
        let p = parse_packet(&bytes).unwrap();
        let mut partial = BTreeMap::new();
        let mut ips = BTreeMap::new();
        collect(&p, &mut partial, &mut ips);
        assert_eq!(partial.len(), 1);
        let (_, peer) = partial.iter().next().unwrap();
        assert_eq!(peer.port, Some(51234));
        assert_eq!(peer.name.as_deref(), Some("MacBook Pro"));
        assert_eq!(peer.caps, 7);
        assert_eq!(
            ips["macbook-pro-51234.local"],
            Ipv4Addr::new(192, 168, 1, 20)
        );
    }

    #[test]
    fn compressed_names_are_followed() {
        // A response with one question ("target.local" at offset 12) and one PTR answer whose name
        // is a pointer to that question, and whose rdata is "y" + the same pointer.
        let mut b = Vec::new();
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&0x8400u16.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        b.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&encode_name("target.local")); // offset 12
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&CLASS_IN.to_be_bytes());
        b.extend_from_slice(&[0xC0, 12]); // answer name -> question
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&CLASS_IN.to_be_bytes());
        b.extend_from_slice(&TTL.to_be_bytes());
        let rdata = [1u8, b'y', 0xC0, 12];
        b.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        b.extend_from_slice(&rdata);
        let p = parse_packet(&b).unwrap();
        assert_eq!(p.questions[0].name, "target.local");
        assert_eq!(p.records[0].name, "target.local");
        let RData::Ptr(t) = &p.records[0].rdata else {
            panic!()
        };
        assert_eq!(t, "y.target.local");
    }

    #[test]
    fn hostile_packets_are_errors_not_panics() {
        assert!(parse_packet(&[]).is_err());
        assert!(
            parse_packet(&[0u8; 12]).is_ok(),
            "an empty packet is valid DNS, not a crash"
        );
        let mut loop_ptr = vec![0u8; 12];
        loop_ptr[6..8].copy_from_slice(&1u16.to_be_bytes());
        loop_ptr.extend_from_slice(&[0xC0, 12]); // record name points at itself
        assert!(parse_packet(&loop_ptr).is_err());
    }

    #[test]
    fn txt_values_survive_spaces_and_equals() {
        let pairs = vec![
            ("name".to_string(), "A = B".to_string()),
            ("caps".to_string(), "7".to_string()),
        ];
        let bytes = encode_response(
            0,
            &[Answer {
                name: "x.local".into(),
                rtype: TYPE_TXT,
                class: CLASS_IN,
                ttl: 60,
                rdata: encode_txt(&pairs),
            }],
        );
        let p = parse_packet(&bytes).unwrap();
        let RData::Txt(got) = &p.records[0].rdata else {
            panic!()
        };
        assert_eq!(got[0].0, "name");
        assert_eq!(got[0].1, "A = B");
        assert_eq!(got[1].1, "7");
    }

    #[test]
    fn goodbye_packet_with_zero_ttl_removes_peer() {
        let rec = Records {
            instance: format!("Switch.{SERVICE}"),
            host: "switch.local".into(),
            port: 9999,
            ip: Ipv4Addr::new(192, 168, 1, 42),
            txt: vec![
                ("name".into(), "Switch".into()),
                ("version".into(), "1".into()),
                ("caps".into(), "1".into()),
            ],
        };
        let mut partial = BTreeMap::new();
        let mut a_records = BTreeMap::new();
        let announce = parse_packet(&rec.response(0, TTL)).unwrap();
        collect(&announce, &mut partial, &mut a_records);
        assert_eq!(partial.len(), 1);
        assert_eq!(a_records.len(), 1);

        let goodbye = parse_packet(&rec.response(0, 0)).unwrap();
        collect(&goodbye, &mut partial, &mut a_records);
        assert!(partial.is_empty(), "TTL=0 goodbye must remove peer");
        assert!(a_records.is_empty(), "TTL=0 goodbye must remove A record");

        // A standalone goodbye for an unseen peer must not add it
        collect(&goodbye, &mut partial, &mut a_records);
        assert!(partial.is_empty());
        assert!(a_records.is_empty());
    }
}
