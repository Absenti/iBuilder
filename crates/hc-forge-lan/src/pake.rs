//! Protocol v2 (`IBFL0002`): SPAKE2 (Ristretto255) pairing with a 6-digit code + AES-256-GCM
//! authenticated encrypted channel with strict monotonic sequence numbers.
//!
//! Security properties:
//! - Mutual authentication from a short 6-digit pairing code (SPAKE2 over prime-order Ristretto255:
//!   no small-subgroup or cofactor attacks, no offline dictionary attack from passive eavesdropping).
//! - Explicit mutual HMAC-SHA256 key confirmation bound to the full canonical length-prefixed
//!   transcript (including both random 16-byte nonces, public values, shared secret, and identities).
//! - Separate directional AES-256-GCM keys (`c2s` / `s2c`) derived via HKDF-SHA256.
//! - 96-bit nonces `dir_tag(4) || seq_le(8)` with strictly monotonic `u64` sequence numbers per
//!   direction; the 24-byte outer header is authenticated as AAD. Replays, re-orderings, truncations,
//!   and single-bit header or ciphertext modifications fail authentication immediately.

use std::fmt;
use std::io::{Read, Write};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit};
use curve25519_dalek::constants::RISTRETTO_BASEPOINT_POINT;
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::error::{Error, Result};
use crate::proto::MAX_FRAME_PAYLOAD;

pub const MAGIC_V2: [u8; 8] = *b"IBFL0002";
pub const VERSION_V2: u16 = 2;
pub const RECORD_HEADER_LEN: usize = 24;
pub const AEAD_TAG_LEN: usize = 16;
pub const MAX_ENCRYPTED_PAYLOAD: usize = MAX_FRAME_PAYLOAD + AEAD_TAG_LEN;

/// Wire record types for `IBFL0002`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordType {
    /// Client -> Server: `pA (32B) || client_nonce (16B)`
    PakeClientHello = 0x01,
    /// Server -> Client: `pB (32B) || server_nonce (16B) || confirm_s2c (32B)`
    PakeServerHello = 0x02,
    /// Client -> Server: `confirm_c2s (32B)`
    PakeClientConfirm = 0x03,
    /// Bidirectional AEAD-encrypted application record (valid ONLY after handshake completes).
    EncryptedApp = 0x10,
    /// Unencrypted handshake failure notice (never carries application data).
    HandshakeError = 0x1F,
}

impl RecordType {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0x01 => Self::PakeClientHello,
            0x02 => Self::PakeServerHello,
            0x03 => Self::PakeClientConfirm,
            0x10 => Self::EncryptedApp,
            0x1F => Self::HandshakeError,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Initiator (iPad receiving a game).
    Client,
    /// Responder (iPhone serving a game).
    Server,
}

const CONTEXT_LABEL: &[u8] = b"iBuilderNX-IBFL0002-SPAKE2-Ristretto255-AES256GCM-v1";
const CLIENT_ID: &[u8] = b"ibuildernx-ipad-client";
const SERVER_ID: &[u8] = b"ibuildernx-iphone-server";

/// Generates a cryptographically random 6-digit pairing code (`"000000"`..`"999999"`) using
/// rejection sampling to avoid modulo bias.
pub fn generate_pairing_code() -> Result<String> {
    let limit: u32 = (u32::MAX / 1_000_000) * 1_000_000;
    loop {
        let mut buf = [0u8; 4];
        getrandom::fill(&mut buf).map_err(|e| Error::Protocol(format!("OS RNG failed: {e}")))?;
        let n = u32::from_le_bytes(buf);
        if n < limit {
            return Ok(format!("{:06}", n % 1_000_000));
        }
    }
}

/// Validates that a pairing code consists of exactly 6 ASCII decimal digits.
pub fn validate_pairing_code(code: &str) -> Result<()> {
    if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(Error::AuthenticationFailed(
            "pairing code must be exactly 6 digits".into(),
        ))
    }
}

fn generator_m() -> RistrettoPoint {
    RistrettoPoint::hash_from_bytes::<Sha512>(b"IBFL0002-SPAKE2-M-Ristretto255-v1")
}

fn generator_n() -> RistrettoPoint {
    RistrettoPoint::hash_from_bytes::<Sha512>(b"IBFL0002-SPAKE2-N-Ristretto255-v1")
}

fn password_scalar(code: &str) -> Scalar {
    let mut h = Sha512::new();
    h.update(b"IBFL0002-SPAKE2-password-v1:");
    h.update(code.as_bytes());
    let mut digest = [0u8; 64];
    digest.copy_from_slice(&h.finalize());
    let s = Scalar::from_bytes_mod_order_wide(&digest);
    digest.zeroize();
    s
}

fn random_scalar() -> Result<Scalar> {
    let mut wide = [0u8; 64];
    getrandom::fill(&mut wide).map_err(|e| Error::Protocol(format!("OS RNG failed: {e}")))?;
    let s = Scalar::from_bytes_mod_order_wide(&wide);
    wide.zeroize();
    Ok(s)
}

fn random_nonce16() -> Result<[u8; 16]> {
    let mut n = [0u8; 16];
    getrandom::fill(&mut n).map_err(|e| Error::Protocol(format!("OS RNG failed: {e}")))?;
    Ok(n)
}

fn put_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct SessionKeys {
    confirm_c2s: [u8; 32],
    confirm_s2c: [u8; 32],
    key_c2s: [u8; 32],
    key_s2c: [u8; 32],
    transcript_hash: [u8; 32],
}

impl Drop for SessionKeys {
    fn drop(&mut self) {
        self.confirm_c2s.zeroize();
        self.confirm_s2c.zeroize();
        self.key_c2s.zeroize();
        self.key_s2c.zeroize();
        self.transcript_hash.zeroize();
    }
}

fn derive_session_keys(
    client_nonce: &[u8; 16],
    server_nonce: &[u8; 16],
    pa: &[u8; 32],
    pb: &[u8; 32],
    k_point: &RistrettoPoint,
    w: &Scalar,
) -> Result<SessionKeys> {
    let mut k_bytes = k_point.compress().to_bytes();
    let mut w_bytes = w.to_bytes();

    let mut tt = Vec::with_capacity(256);
    put_lp(&mut tt, CONTEXT_LABEL);
    put_lp(&mut tt, CLIENT_ID);
    put_lp(&mut tt, SERVER_ID);
    put_lp(&mut tt, client_nonce);
    put_lp(&mut tt, server_nonce);
    put_lp(&mut tt, pa);
    put_lp(&mut tt, pb);
    put_lp(&mut tt, &k_bytes);
    put_lp(&mut tt, &w_bytes);

    let transcript_hash: [u8; 32] = Sha256::digest(&tt).into();
    let hk = Hkdf::<Sha256>::new(Some(b"IBFL0002-HKDF-salt-v1"), &tt);

    tt.zeroize();
    k_bytes.zeroize();
    w_bytes.zeroize();

    let mut confirm_c2s = [0u8; 32];
    let mut confirm_s2c = [0u8; 32];
    let mut key_c2s = [0u8; 32];
    let mut key_s2c = [0u8; 32];

    hk.expand(b"IBFL0002-confirm-c2s", &mut confirm_c2s)
        .map_err(|_| Error::Protocol("hkdf expand confirm_c2s failed".into()))?;
    hk.expand(b"IBFL0002-confirm-s2c", &mut confirm_s2c)
        .map_err(|_| Error::Protocol("hkdf expand confirm_s2c failed".into()))?;
    hk.expand(b"IBFL0002-aead-c2s", &mut key_c2s)
        .map_err(|_| Error::Protocol("hkdf expand key_c2s failed".into()))?;
    hk.expand(b"IBFL0002-aead-s2c", &mut key_s2c)
        .map_err(|_| Error::Protocol("hkdf expand key_s2c failed".into()))?;

    Ok(SessionKeys {
        confirm_c2s,
        confirm_s2c,
        key_c2s,
        key_s2c,
        transcript_hash,
    })
}

type HmacSha256 = Hmac<Sha256>;

fn compute_confirm_mac(key: &[u8; 32], label: &[u8], transcript_hash: &[u8; 32]) -> [u8; 32] {
    let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(key).expect("32-byte HMAC key");
    mac.update(label);
    mac.update(transcript_hash);
    mac.finalize().into_bytes().into()
}

/// Encodes a 24-byte `IBFL0002` outer header.
pub fn encode_record_header(
    rec_type: RecordType,
    flags: u8,
    seq: u64,
    len: u32,
) -> [u8; RECORD_HEADER_LEN] {
    let mut h = [0u8; RECORD_HEADER_LEN];
    h[0..8].copy_from_slice(&MAGIC_V2);
    h[8] = rec_type as u8;
    h[9] = flags;
    h[10..12].copy_from_slice(&VERSION_V2.to_le_bytes());
    h[12..20].copy_from_slice(&seq.to_le_bytes());
    h[20..24].copy_from_slice(&len.to_le_bytes());
    h
}

/// Decoded outer `IBFL0002` wire record: `(raw_header, record_type, flags, seq, payload)`.
pub type RawRecord = ([u8; RECORD_HEADER_LEN], RecordType, u8, u64, Vec<u8>);

/// Reads one framed `IBFL0002` record from the wire, returning `(raw_header, type, flags, seq, payload)`.
pub fn read_raw_record<R: Read>(r: &mut R, max_len: usize) -> Result<RawRecord> {
    let mut hdr = [0u8; RECORD_HEADER_LEN];
    match r.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Error::Closed),
        Err(e) => return Err(Error::Io(e)),
    }
    let magic: [u8; 8] = hdr[0..8].try_into().unwrap();
    if magic != MAGIC_V2 {
        return Err(Error::BadMagic(magic));
    }
    let version = u16::from_le_bytes(hdr[10..12].try_into().unwrap());
    if version != VERSION_V2 {
        return Err(Error::UnsupportedVersion(version));
    }
    let rec_type = RecordType::from_u8(hdr[8]).ok_or(Error::UnknownKind(hdr[8]))?;
    let flags = hdr[9];
    let seq = u64::from_le_bytes(hdr[12..20].try_into().unwrap());
    let len = u32::from_le_bytes(hdr[20..24].try_into().unwrap()) as usize;
    if len > max_len {
        return Err(Error::FrameTooLarge {
            len: len as u64,
            max: max_len,
        });
    }
    let mut payload = vec![0u8; len];
    match r.read_exact(&mut payload) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Error::Closed),
        Err(e) => return Err(Error::Io(e)),
    }
    Ok((hdr, rec_type, flags, seq, payload))
}

pub fn write_raw_record<W: Write>(
    w: &mut W,
    rec_type: RecordType,
    flags: u8,
    seq: u64,
    payload: &[u8],
) -> Result<()> {
    if payload.len() > MAX_ENCRYPTED_PAYLOAD {
        return Err(Error::FrameTooLarge {
            len: payload.len() as u64,
            max: MAX_ENCRYPTED_PAYLOAD,
        });
    }
    let hdr = encode_record_header(rec_type, flags, seq, payload.len() as u32);
    w.write_all(&hdr)?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

/// A well-formed `PakeClientHello` read by [`SecureChannel::read_client_hello`], waiting for
/// [`SecureChannel::finish_server_handshake`].
pub struct ClientHello {
    pa_bytes: [u8; 32],
    pa_point: RistrettoPoint,
    client_nonce: [u8; 16],
}

impl fmt::Debug for ClientHello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientHello").finish_non_exhaustive()
    }
}

/// Bidirectional AEAD-encrypted channel established after a verified SPAKE2 handshake.
pub struct SecureChannel {
    role: Role,
    send_key: [u8; 32],
    recv_key: [u8; 32],
    send_seq: u64,
    recv_seq: u64,
    session_fingerprint: [u8; 32],
}

impl fmt::Debug for SecureChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecureChannel")
            .field("role", &self.role)
            .field("send_seq", &self.send_seq)
            .field("recv_seq", &self.recv_seq)
            .field("session_fingerprint", &crate::hex(self.session_fingerprint))
            .finish()
    }
}

impl Drop for SecureChannel {
    fn drop(&mut self) {
        self.send_key.zeroize();
        self.recv_key.zeroize();
        self.session_fingerprint.zeroize();
    }
}

impl SecureChannel {
    /// Performs the client-side (iPad) SPAKE2 handshake + mutual key confirmation over `stream`.
    pub fn handshake_client<S: Read + Write>(stream: &mut S, pairing_code: &str) -> Result<Self> {
        validate_pairing_code(pairing_code)?;
        let mut w = password_scalar(pairing_code);
        let mut x = random_scalar()?;
        let client_nonce = random_nonce16()?;

        let pa_point = RISTRETTO_BASEPOINT_POINT * x + generator_m() * w;
        let pa_bytes = pa_point.compress().to_bytes();

        let mut hello = Vec::with_capacity(48);
        hello.extend_from_slice(&pa_bytes);
        hello.extend_from_slice(&client_nonce);
        write_raw_record(stream, RecordType::PakeClientHello, 0, 0, &hello)?;

        let (_, rec_type, flags, seq, payload) = read_raw_record(stream, 256)?;
        if rec_type == RecordType::HandshakeError {
            w.zeroize();
            x.zeroize();
            let msg = String::from_utf8_lossy(&payload).into_owned();
            if msg.contains("locked") {
                return Err(Error::LockedOut);
            }
            return Err(Error::AuthenticationFailed(msg));
        }
        if rec_type != RecordType::PakeServerHello || flags != 0 || seq != 0 || payload.len() != 80
        {
            w.zeroize();
            x.zeroize();
            return Err(Error::AuthenticationFailed(
                "unexpected or malformed PAKE server hello".into(),
            ));
        }

        let pb_bytes: [u8; 32] = payload[0..32].try_into().unwrap();
        let server_nonce: [u8; 16] = payload[32..48].try_into().unwrap();
        let got_server_mac: [u8; 32] = payload[48..80].try_into().unwrap();

        let pb_point = CompressedRistretto(pb_bytes).decompress().ok_or_else(|| {
            w.zeroize();
            x.zeroize();
            Error::AuthenticationFailed("invalid server Ristretto point".into())
        })?;

        let k_point = (pb_point - generator_n() * w) * x;
        let keys = derive_session_keys(
            &client_nonce,
            &server_nonce,
            &pa_bytes,
            &pb_bytes,
            &k_point,
            &w,
        )?;
        w.zeroize();
        x.zeroize();

        let expected_server_mac = compute_confirm_mac(
            &keys.confirm_s2c,
            b"IBFL0002-server-confirm",
            &keys.transcript_hash,
        );
        if got_server_mac.ct_eq(&expected_server_mac).unwrap_u8() != 1 {
            return Err(Error::AuthenticationFailed(
                "server key confirmation failed (wrong code or MITM)".into(),
            ));
        }

        let client_mac = compute_confirm_mac(
            &keys.confirm_c2s,
            b"IBFL0002-client-confirm",
            &keys.transcript_hash,
        );
        write_raw_record(stream, RecordType::PakeClientConfirm, 0, 1, &client_mac)?;

        Ok(SecureChannel {
            role: Role::Client,
            send_key: keys.key_c2s,
            recv_key: keys.key_s2c,
            send_seq: 0,
            recv_seq: 0,
            session_fingerprint: keys.transcript_hash,
        })
    }

    /// Performs the server-side (iPhone) SPAKE2 handshake + mutual key confirmation over `stream`.
    /// Any non-handshake record (e.g. premature encrypted/LIST/GET) is rejected immediately.
    pub fn handshake_server<S: Read + Write>(stream: &mut S, pairing_code: &str) -> Result<Self> {
        validate_pairing_code(pairing_code)?;
        let hello = Self::read_client_hello(stream)?;
        Self::finish_server_handshake(stream, pairing_code, hello)
    }

    /// First half of [`handshake_server`](Self::handshake_server): reads and validates the
    /// `PakeClientHello`. Nothing here depends on the pairing code, so a caller can count a pairing
    /// attempt only once a well-formed hello arrived (a port scan or an idle socket is not a guess).
    pub fn read_client_hello<S: Read + Write>(stream: &mut S) -> Result<ClientHello> {
        let (_, rec_type, flags, seq, payload) = read_raw_record(stream, 256)?;
        if rec_type != RecordType::PakeClientHello || flags != 0 || seq != 0 || payload.len() != 48
        {
            let _ = write_raw_record(
                stream,
                RecordType::HandshakeError,
                0,
                0,
                b"pairing required before any command",
            );
            return Err(Error::AuthenticationFailed(
                "client attempted command before SPAKE2 pairing".into(),
            ));
        }

        let pa_bytes: [u8; 32] = payload[0..32].try_into().unwrap();
        let client_nonce: [u8; 16] = payload[32..48].try_into().unwrap();
        let pa_point = CompressedRistretto(pa_bytes)
            .decompress()
            .ok_or_else(|| Error::AuthenticationFailed("invalid client Ristretto point".into()))?;
        Ok(ClientHello {
            pa_bytes,
            pa_point,
            client_nonce,
        })
    }

    /// Second half of [`handshake_server`](Self::handshake_server): answers `hello` with the
    /// `PakeServerHello` (this is where the pairing code is tested) and checks the client confirm.
    pub fn finish_server_handshake<S: Read + Write>(
        stream: &mut S,
        pairing_code: &str,
        hello: ClientHello,
    ) -> Result<Self> {
        validate_pairing_code(pairing_code)?;
        let ClientHello {
            pa_bytes,
            pa_point,
            client_nonce,
        } = hello;
        let mut w = password_scalar(pairing_code);
        let mut y = random_scalar()?;
        let server_nonce = random_nonce16()?;

        let pb_point = RISTRETTO_BASEPOINT_POINT * y + generator_n() * w;
        let pb_bytes = pb_point.compress().to_bytes();
        let k_point = (pa_point - generator_m() * w) * y;

        let keys = derive_session_keys(
            &client_nonce,
            &server_nonce,
            &pa_bytes,
            &pb_bytes,
            &k_point,
            &w,
        )?;
        w.zeroize();
        y.zeroize();

        let server_mac = compute_confirm_mac(
            &keys.confirm_s2c,
            b"IBFL0002-server-confirm",
            &keys.transcript_hash,
        );
        let mut srv_hello = Vec::with_capacity(80);
        srv_hello.extend_from_slice(&pb_bytes);
        srv_hello.extend_from_slice(&server_nonce);
        srv_hello.extend_from_slice(&server_mac);
        write_raw_record(stream, RecordType::PakeServerHello, 0, 0, &srv_hello)?;

        let (_, c_type, c_flags, c_seq, c_payload) = read_raw_record(stream, 256)?;
        if c_type != RecordType::PakeClientConfirm
            || c_flags != 0
            || c_seq != 1
            || c_payload.len() != 32
        {
            return Err(Error::AuthenticationFailed(
                "missing or malformed client key confirmation".into(),
            ));
        }
        let expected_client_mac = compute_confirm_mac(
            &keys.confirm_c2s,
            b"IBFL0002-client-confirm",
            &keys.transcript_hash,
        );
        if c_payload.as_slice().ct_eq(&expected_client_mac).unwrap_u8() != 1 {
            return Err(Error::AuthenticationFailed(
                "client key confirmation failed (wrong code or MITM)".into(),
            ));
        }

        Ok(SecureChannel {
            role: Role::Server,
            send_key: keys.key_s2c,
            recv_key: keys.key_c2s,
            send_seq: 0,
            recv_seq: 0,
            session_fingerprint: keys.transcript_hash,
        })
    }

    pub fn session_fingerprint(&self) -> [u8; 32] {
        self.session_fingerprint
    }

    fn nonce_for(dir_tag: &[u8; 4], seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[0..4].copy_from_slice(dir_tag);
        n[4..12].copy_from_slice(&seq.to_le_bytes());
        n
    }

    fn send_dir_tag(&self) -> &'static [u8; 4] {
        match self.role {
            Role::Client => b"C2S\0",
            Role::Server => b"S2C\0",
        }
    }

    fn recv_dir_tag(&self) -> &'static [u8; 4] {
        match self.role {
            Role::Client => b"S2C\0",
            Role::Server => b"C2S\0",
        }
    }

    /// Encrypts `plaintext` with AES-256-GCM (binding the 24-byte outer header as AAD) and writes it.
    pub fn send_encrypted<W: Write>(&mut self, w: &mut W, plaintext: &[u8]) -> Result<()> {
        if plaintext.len() > MAX_FRAME_PAYLOAD {
            return Err(Error::FrameTooLarge {
                len: plaintext.len() as u64,
                max: MAX_FRAME_PAYLOAD,
            });
        }
        if self.send_seq == u64::MAX {
            return Err(Error::Protocol("sequence number exhausted".into()));
        }
        let seq = self.send_seq;
        let ct_len = (plaintext.len() + AEAD_TAG_LEN) as u32;
        let hdr = encode_record_header(RecordType::EncryptedApp, 0, seq, ct_len);
        let nonce_bytes = Self::nonce_for(self.send_dir_tag(), seq);
        let cipher = Aes256Gcm::new((&self.send_key).into());
        let ciphertext = cipher
            .encrypt(
                (&nonce_bytes).into(),
                Payload {
                    msg: plaintext,
                    aad: &hdr,
                },
            )
            .map_err(|_| Error::AuthenticationFailed("AEAD encrypt failed".into()))?;
        self.send_seq += 1;
        w.write_all(&hdr)?;
        w.write_all(&ciphertext)?;
        w.flush()?;
        Ok(())
    }

    /// Reads, sequence-checks, and AES-256-GCM decrypts the next application record.
    pub fn recv_encrypted<R: Read>(&mut self, r: &mut R) -> Result<Vec<u8>> {
        let (hdr, rec_type, flags, seq, ciphertext) = read_raw_record(r, MAX_ENCRYPTED_PAYLOAD)?;
        if rec_type != RecordType::EncryptedApp || flags != 0 {
            return Err(Error::AuthenticationFailed(
                "unexpected record type or flags on encrypted channel".into(),
            ));
        }
        if seq != self.recv_seq {
            return Err(Error::AuthenticationFailed(format!(
                "sequence mismatch (replay or out-of-order): expected {}, got {seq}",
                self.recv_seq
            )));
        }
        if ciphertext.len() < AEAD_TAG_LEN {
            return Err(Error::AuthenticationFailed("truncated AEAD record".into()));
        }
        let nonce_bytes = Self::nonce_for(self.recv_dir_tag(), seq);
        let cipher = Aes256Gcm::new((&self.recv_key).into());
        let plaintext = cipher
            .decrypt(
                (&nonce_bytes).into(),
                Payload {
                    msg: &ciphertext,
                    aad: &hdr,
                },
            )
            .map_err(|_| {
                Error::AuthenticationFailed("AEAD tag verification failed (tampered frame)".into())
            })?;
        self.recv_seq = self
            .recv_seq
            .checked_add(1)
            .ok_or_else(|| Error::Protocol("receive sequence overflow".into()))?;
        Ok(plaintext)
    }
}
