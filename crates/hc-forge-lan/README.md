# hc-forge-lan — HyperForge LAN

Moves an already-built game from a Mac to an iPhone (or back) over the local network: no Files app,
no iCloud, no cloud service. The Mac (or the phone) runs a small Rust server; the other side lists
the games it serves and downloads one with resumable byte ranges.

This is the Sprint 4 crate of the blueprint (`crates/hc-forge-lan`), exposed as the two binaries
`hyperforge-server` and `hyperforge-client`, plus a library the iOS shell can link.

## What is in the box

| Piece | What it does |
|---|---|
| `proto` | `IBFL0001` framing: 20-byte header, magic + kind + version + length + CRC-32, 1 MiB payload cap, messages `HELLO`, `HELLO_ACK`, `LIST`, `LIST_REPLY`, `GET`, `DATA`, `END`, `ERROR` |
| `catalog` | Scans a games folder, reads `game.tsv`, resolves the payload, hashes it (streaming SHA-256) |
| `server` | `TcpListener` on `0.0.0.0:0`, one thread per connection, Range `GET`, 256 KiB `DATA` frames, `END` with byte count + SHA-256 |
| `client` | `HELLO` + `LIST`, downloads in 4 MiB chunks, appends to `.part`, resumes from the part length, verifies SHA-256, renames |
| `discovery` | Real mDNS/DNS-SD subset for `_hyperforge._tcp` **and** a local rendezvous file fallback, clearly labelled |

No `unsafe` (`#![deny(unsafe_code)]`), no global mutable state, no cloud dependency, no tokio.

## Games folder layout

```text
<root>/
  0100AAAAAAAAAAAA/
    game.tsv        # key<TAB>value rows, '#' comments (the engine's profile table)
    framework       # the payload bytes: any single file
  0100BBBBBBBBBBBB/
    game.tsv
    game.nsp        # payload= may name it explicitly
```

`game.tsv` keys read by the catalog:

| key | meaning |
|---|---|
| `title_id` | optional; must match the folder name (16 hex digits, case-insensitive) |
| `name` | display name (default: title id) |
| `version` | version string (default: `build` row, else `0.0.0`) |
| `payload` | relative file inside the game folder; default tries `framework`, `game.nsp`, `game.nup`, `payload.bin`, `game.bin`, else the only file besides `game.tsv` |
| `sha256` | optional 64 hex chars; when present the server does not re-hash at startup |

A `payload` path is canonicalized and must stay inside `<root>`: absolute paths, `..` components and
symlinks escaping the root are refused (`Error::UnsafePath`), both at scan time and again when a
`GET` opens the file.

## Protocol

```text
offset size field
0      8    magic "IBFL0001"
8      1    kind   HELLO=1 HELLO_ACK=2 LIST=3 LIST_REPLY=4 GET=5 DATA=6 END=7 ERROR=8
9      1    flags  reserved (0)
10     2    version 1, little endian
12     4    payload length, little endian, max 1 048 576
16     4    CRC-32/IEEE of the payload only, little endian
20     N    payload
```

* Strings are `u16` length + UTF-8; integers are little endian.
* `HELLO` / `HELLO_ACK`: name, version, capability bits (`RANGE`, `SHA256`, `RESUME`).
* Kinds 9 / 10 and capability bit 3 are retired (`RETIRED_KINDS`, `RETIRED_CAPS`): they belonged
  to a removed remote shader compiler and are never reused. A frame of kind 9 or 10 is an unknown
  kind. Shaders are compiled on the iPhone only; this crate serves games.
* `LIST` / `LIST_REPLY`: count + (title id, name, version, payload name, size, optional SHA-256).
* `GET`: title id, offset, length (`0` = to EOF). One request is capped at 64 MiB server-side; the
  client asks for 4 MiB at a time.
* `DATA`: offset + 1..=256 KiB of bytes. `END`: complete/eof flags, bytes, total size, SHA-256.
  `ERROR`: code + message.
* A declared length over 1 MiB, a bad magic, an unknown kind, a wrong version or a CRC mismatch
  closes the connection **before** the payload is trusted. An unknown game or an offset past EOF
  gets an `ERROR` frame and the session stays usable.

## Run it

```bash
cargo run -p hc-forge-lan --bin hyperforge-server --release -- --root /path/to/games
# hyperforge-server 0.1.0 (protocol IBFL0001)
# games      : 2 ...
# listening  : 0.0.0.0:55971
# advertised : my-mac at 192.168.1.20:55971 (source mdns)
# bonjour    : my-mac._hyperforge._tcp.local.

cargo run -p hc-forge-lan --bin hyperforge-client --release -- list 192.168.1.20:55971
cargo run -p hc-forge-lan --bin hyperforge-client --release -- download 192.168.1.20:55971 0100AAAAAAAAAAAA --dest ~/Games
cargo run -p hc-forge-lan --bin hyperforge-client --release -- verify 192.168.1.20:55971 0100AAAAAAAAAAAA ~/Games/0100AAAAAAAAAAAA/framework
```

The server prints the LAN address and the exact client command to type on the other device, even
when discovery is unavailable. Flags: `--name`, `--bind`, `--no-mdns`, `--rendezvous FILE`,
`--no-rendezvous`, `--verbose`.

### Resume and verification

The client writes `<dest>/<TitleID>/<payload>.part` and only appends frames whose `DATA.offset`
equals the current part length. After a cut, calling `download` again (or `fetch_resumable`, which
reconnects up to N times) asks for the bytes from the part length. Only when every byte is present
is the file hashed; the `.part` is renamed only if the SHA-256 announced by `LIST` matches. A
mismatch is `Error::Sha256Mismatch` and the `.part` is left in place. `verify <title-id> <path>`
hashes any local file and compares it with the server's `LIST`.

## Discovery: what is really Bonjour, and what is not

`_hyperforge._tcp` is implemented **for real as mDNS/DNS-SD** in `src/discovery/mdns.rs`:

* sockets bound to `0.0.0.0:5353` with `SO_REUSEADDR` + `SO_REUSEPORT`, joined to `224.0.0.251`;
* records PTR (`_hyperforge._tcp.local.`), SRV, TXT (`name=`, `version=`, `caps=`, `proto=`) and A;
* unsolicited announcements every 60 s, TTL 120 s, TTL-0 goodbye on drop;
* one-shot browse sends a PTR question with the unicast-response bit and parses compressed names.

So `dns-sd -B _hyperforge._tcp` / a Bonjour browser can see the service, and the crate's own
`browse` sees other mDNS publishers. This was verified on the test machine (see below).

It is a **subset**, and the README says so rather than claiming full Bonjour:

* no probing / conflict resolution, no known-answer suppression, no sleep proxy;
* no IPv6/AAAA records (the A record is the IPv4 LAN address; IPv6-only networks fall back to the
  rendezvous file or a typed address);
* no reliable goodbye on `SIGKILL` (records expire after the TTL);
* two responders on the same host share port 5353 through `SO_REUSEPORT`; the kernel may deliver a
  given multicast query to only one of them, so run one HyperForge server per machine;
* on iOS, multicast needs `com.apple.developer.networking.multicast`; without it, `bind(5353)` or
  `join_multicast` fails and the fallback below is used.

**Fallback (not Bonjour, not cross-device):** `discovery::rendezvous` writes/reads
`~/.hyperforge/peers.tsv` (`$HYPERFORGE_RENDEZVOUS` overrides), one TSV line per peer with a
timestamp; entries older than 600 s are ignored. It exists for sandboxed CI, single-machine tests,
and builds where multicast is blocked. Two phones/Macs on the same Wi-Fi do **not** discover each
other through a local file — for that, mDNS must work, or the user types `host:port`. The server
prints both channels and whether mDNS is actually active (`Advertiser::mdns_active`).

## Verification

```bash
cargo test -p hc-forge-lan --release -- --nocapture
```

`tests/lan_spec.rs` is the required end-to-end proof. It creates two 5 MiB games in a temp folder,
binds the server on `0.0.0.0:0`, connects on `127.0.0.1`, lists both games, downloads through a
proxy that closes the connection after ~2.4 MiB, then reconnects and resumes, compares SHA-256 and
every byte, verifies a corrupted copy fails, exercises an exact Range `GET`, and sends three
malformed frames (bad magic, bad CRC, declared length 1 MiB + 1) that the server refuses without
waiting for the payload.

Measured on 2026-11-28 (macOS, release):

```text
1. server bound on 0.0.0.0:55983 (0.0.0.0, ephemeral port), reachable at 127.0.0.1:55983
2. HELLO accepted: server "integration-mac" v0.1.0-test, client caps 0x7
   LIST -> 2 games
   0100AAAAAAAAAAAA  v1.0.0  5242880 bytes  Game Alpha  sha256=fe96f1ab…
   0100BBBBBBBBBBBB  v2.1.0  5242880 bytes  Game Beta   sha256=752df56e…
3. cut proxy forwarded 2490874 bytes server->client then closed; client error: connection closed by the peer
   partial file …/framework.part = 2359296 bytes
4. resumed on a NEW connection at offset 2359296: resumed_from=2359296, fetched=2883584, chunks=1
   final …/framework = 5242880 bytes, sha256 fe96f1ab… == LIST fe96f1ab…
5. game B downloaded fresh: resumed_from=0, fetched=5242880, chunks=2
6. verify(framework) -> true; verify(corrupted copy) -> false
7. GET offset=1000 length=1234 -> 1234 exact bytes, END.complete=false
8. bad magic -> server closed after 0 reply bytes in 15ms
   bad CRC32 -> server closed after 0 reply bytes in 19ms
   declared 1048577-byte payload (> 1048576 cap) -> closed after 0 bytes in 19ms without waiting for it
9. after the malformed frames, a normal LIST still returns 2 games
10. server stopped cleanly
```

`tests/discovery_live.rs` advertises a real `_hyperforge._tcp` service and browses for it; on a host
without multicast it prints `SKIP` instead of pretending. On the test machine it found the service
via `mdns`.

## Limits and security

This is a LAN transfer tool, not an Internet service: no authentication, no encryption, no
discovery beyond the local link. Bind it to a trusted network. The protocol's own guards are the
1 MiB frame cap, the 64 MiB per-`GET` cap, 30 s read / 60 s write timeouts, path containment, and
the SHA-256 check before the final rename.
