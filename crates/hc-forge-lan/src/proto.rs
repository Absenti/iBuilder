//! The IBFL0001 wire protocol.
//!
//! Every message is one frame:
//!
//! ```text
//! offset  size  field
//! 0       8     magic   "IBFL0001"
//! 8       1     kind    HELLO=1 HELLO_ACK=2 LIST=3 LIST_REPLY=4 GET=5 DATA=6 END=7 ERROR=8
//!                       (9 and 10 are retired and refused: see [`RETIRED_KINDS`])
//! 9       1     flags   reserved, 0 today
//! 10      2     version 1 (little endian) -- redundant with the magic, checked explicitly
//! 12      4     length  payload length in bytes (little endian), <= 1 MiB
//! 16      4     crc32   CRC-32/IEEE of the payload only (little endian)
//! 20      N     payload
//! ```
//!
//! All integers inside payloads are little endian. Strings are a `u16` byte length followed by
//! UTF-8. A frame whose length is over [`MAX_FRAME_PAYLOAD`] is refused **from the header**, before
//! any allocation; a frame whose CRC does not match is refused before its payload is parsed.
//! Nothing here panics on hostile input: every read is bounds-checked.

use std::io::{Read, Write};

use crate::crc::{crc32, crc32_update};
use crate::error::{Error, Result};

pub const MAGIC: [u8; 8] = *b"IBFL0001";
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 20;
/// Hard cap on the payload of every frame (HELLO, LIST, GET, DATA, END, ERROR): 1 MiB. This is what a peer that has not authenticated can make us read.
pub const MAX_FRAME_PAYLOAD: usize = 1024 * 1024;
/// A string inside a payload cannot exceed this.
pub const MAX_STRING: usize = 4096;
/// A `LIST_REPLY` cannot announce more games than this.
pub const MAX_LIST_ENTRIES: usize = 4096;
/// One `DATA` frame carries at most 256 KiB, so a 4 MiB client chunk arrives as 16 frames.
pub const MAX_DATA_BYTES: usize = 256 * 1024;
/// Client download chunk size asked for by one `GET` (resume granularity).
pub const CHUNK_SIZE: u64 = 4 * 1024 * 1024;

pub const CAP_RANGE: u32 = 1;
pub const CAP_SHA256: u32 = 1 << 1;
pub const CAP_RESUME: u32 = 1 << 2;
/// Capability bit 3 was `CAP_SHADER_FORGE` (remote shader compilation on a Mac, removed: shaders
/// are compiled on the iPhone only). It stays reserved so a new capability never takes a meaning an
/// older peer still gives it; this implementation never offers it.
pub const RETIRED_CAPS: u32 = 1 << 3;
/// Frame kinds 9 and 10 were `SHADER_JOB` / `SHADER_RESULT` (the same removed feature). They stay
/// reserved, never reused: a frame of either kind is refused as [`Error::UnknownKind`].
pub const RETIRED_KINDS: [u8; 2] = [9, 10];
/// What this implementation offers in `HELLO` / `HELLO_ACK`.
pub const CAPS: u32 = CAP_RANGE | CAP_SHA256 | CAP_RESUME;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Hello = 1,
    HelloAck = 2,
    List = 3,
    ListReply = 4,
    Get = 5,
    Data = 6,
    End = 7,
    Error = 8,
    // 9, 10: retired (RETIRED_KINDS), never reuse
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Hello,
            2 => Kind::HelloAck,
            3 => Kind::List,
            4 => Kind::ListReply,
            5 => Kind::Get,
            6 => Kind::Data,
            7 => Kind::End,
            8 => Kind::Error,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Hello => "HELLO",
            Kind::HelloAck => "HELLO_ACK",
            Kind::List => "LIST",
            Kind::ListReply => "LIST_REPLY",
            Kind::Get => "GET",
            Kind::Data => "DATA",
            Kind::End => "END",
            Kind::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    /// Builds a frame of an already-encoded payload, refusing one over the cap.
    pub fn new(kind: Kind, payload: Vec<u8>) -> Result<Frame> {
        let max = MAX_FRAME_PAYLOAD;
        if payload.len() > max {
            return Err(Error::FrameTooLarge {
                len: payload.len() as u64,
                max,
            });
        }
        Ok(Frame {
            kind,
            flags: 0,
            payload,
        })
    }

    fn header_bytes(&self) -> [u8; HEADER_LEN] {
        let mut head = [0u8; HEADER_LEN];
        head[0..8].copy_from_slice(&MAGIC);
        head[8] = self.kind as u8;
        head[9] = self.flags;
        head[10..12].copy_from_slice(&VERSION.to_le_bytes());
        head[12..16].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        head[16..20].copy_from_slice(&crc32(&self.payload).to_le_bytes());
        head
    }

    /// Encodes header + payload. Infallible: the payload was checked by [`Frame::new`] (and every
    /// builder goes through it).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.header_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn write_to<W: Write>(&self, w: &mut W) -> Result<()> {
        let head = self.header_bytes();
        w.write_all(&head)?;
        if !self.payload.is_empty() {
            w.write_all(&self.payload)?;
        }
        w.flush()?;
        Ok(())
    }

    /// Writes a `DATA` frame directly to `w` without allocating a temporary payload buffer.
    pub fn write_data<W: Write>(w: &mut W, offset: u64, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() || bytes.len() > MAX_DATA_BYTES {
            return Err(Error::Protocol(format!(
                "DATA payload of {} bytes is outside 1..={MAX_DATA_BYTES}",
                bytes.len()
            )));
        }
        let payload_len = 8 + bytes.len();
        if payload_len > MAX_FRAME_PAYLOAD {
            return Err(Error::FrameTooLarge {
                len: payload_len as u64,
                max: MAX_FRAME_PAYLOAD,
            });
        }
        let off_bytes = offset.to_le_bytes();
        let crc = crc32_update(crc32(&off_bytes), bytes);
        let mut head = [0u8; HEADER_LEN + 8];
        head[0..8].copy_from_slice(&MAGIC);
        head[8] = Kind::Data as u8;
        head[9] = 0;
        head[10..12].copy_from_slice(&VERSION.to_le_bytes());
        head[12..16].copy_from_slice(&(payload_len as u32).to_le_bytes());
        head[16..20].copy_from_slice(&crc.to_le_bytes());
        head[20..28].copy_from_slice(&off_bytes);
        w.write_all(&head)?;
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// Reads one frame into a reusable `payload` buffer, returning `(kind, flags)`.
    ///
    /// The header is validated first; a declared length over the cap is refused without reading or
    /// allocating. When `payload` already has sufficient capacity, no new allocation occurs.
    pub fn read_into<R: Read>(r: &mut R, payload: &mut Vec<u8>) -> Result<(Kind, u8)> {
        let mut head = [0u8; HEADER_LEN];
        read_exact_or_closed(r, &mut head)?;
        if head[0..8] != MAGIC {
            let mut m = [0u8; 8];
            m.copy_from_slice(&head[0..8]);
            return Err(Error::BadMagic(m));
        }
        let kind = Kind::from_u8(head[8]).ok_or(Error::UnknownKind(head[8]))?;
        let version = u16::from_le_bytes([head[10], head[11]]);
        if version != VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let len = u32::from_le_bytes([head[12], head[13], head[14], head[15]]) as u64;
        let max = MAX_FRAME_PAYLOAD;
        if len > max as u64 {
            return Err(Error::FrameTooLarge { len, max });
        }
        let expected = u32::from_le_bytes([head[16], head[17], head[18], head[19]]);
        payload.clear();
        let len_usize = len as usize;
        if payload.capacity() >= len_usize {
            // Buffer is already owned by the caller: read directly without reallocating.
            payload.resize(len_usize, 0);
            read_exact_or_closed(r, payload)?;
        } else {
            // Read what arrives, never a buffer of the declared size up front: a header alone costs the peer nothing and us nothing.
            let n = r.take(len).read_to_end(payload)?;
            if (n as u64) < len {
                return Err(Error::Closed);
            }
        }
        let got = crc32(payload);
        if got != expected {
            return Err(Error::CrcMismatch { expected, got });
        }
        Ok((kind, head[9]))
    }

    /// Reads one frame. The header is validated first; a declared length over the cap is refused
    /// without reading or allocating the payload.
    pub fn read_from<R: Read>(r: &mut R) -> Result<Frame> {
        let mut payload = Vec::new();
        let (kind, flags) = Self::read_into(r, &mut payload)?;
        Ok(Frame {
            kind,
            flags,
            payload,
        })
    }
}

fn read_exact_or_closed<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<()> {
    match r.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(Error::Closed),
        Err(e) => Err(Error::Io(e)),
    }
}

// -------------------------------------------------------------------------------------------
// Payload reader / writer
// -------------------------------------------------------------------------------------------

/// A bounds-checked cursor over a frame payload. Any short read is [`Error::Protocol`].
#[derive(Debug)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }

    fn need(&self, n: usize) -> Result<()> {
        if self.pos + n > self.buf.len() {
            return Err(Error::Protocol(format!(
                "payload truncated: need {n} more bytes at offset {}, have {}",
                self.pos,
                self.buf.len() - self.pos
            )));
        }
        Ok(())
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.need(2)?;
        let v = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.need(4)?;
        let mut b = [0u8; 4];
        b.copy_from_slice(&self.buf[self.pos..self.pos + 4]);
        self.pos += 4;
        Ok(u32::from_le_bytes(b))
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.need(8)?;
        let mut b = [0u8; 8];
        b.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_le_bytes(b))
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn string(&mut self) -> Result<String> {
        let n = self.u16()? as usize;
        if n > MAX_STRING {
            return Err(Error::Protocol(format!(
                "string of {n} bytes exceeds {MAX_STRING}"
            )));
        }
        let b = self.bytes(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| Error::Protocol("string is not UTF-8".into()))
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Refuses trailing bytes: a payload that decodes but carries garbage is malformed.
    pub fn finish(&self) -> Result<()> {
        if self.pos != self.buf.len() {
            return Err(Error::Protocol(format!(
                "{} trailing byte(s) after the message",
                self.buf.len() - self.pos
            )));
        }
        Ok(())
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    if s.len() > MAX_STRING {
        return Err(Error::Protocol(format!(
            "string of {} bytes exceeds {MAX_STRING}",
            s.len()
        )));
    }
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn put_sha(out: &mut Vec<u8>, sha: Option<[u8; 32]>) {
    match sha {
        Some(h) => {
            out.push(1);
            out.extend_from_slice(&h);
        }
        None => out.push(0),
    }
}

fn get_sha(r: &mut Reader<'_>) -> Result<Option<[u8; 32]>> {
    match r.u8()? {
        0 => Ok(None),
        1 => {
            let mut h = [0u8; 32];
            h.copy_from_slice(r.bytes(32)?);
            Ok(Some(h))
        }
        v => Err(Error::Protocol(format!("invalid sha256 presence byte {v}"))),
    }
}

// -------------------------------------------------------------------------------------------
// Messages
// -------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub name: String,
    pub version: String,
    pub caps: u32,
}

impl Hello {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        put_str(&mut out, &self.name)?;
        put_str(&mut out, &self.version)?;
        out.extend_from_slice(&self.caps.to_le_bytes());
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<Hello> {
        let mut r = Reader::new(b);
        let name = r.string()?;
        let version = r.string()?;
        let caps = r.u32()?;
        r.finish()?;
        Ok(Hello {
            name,
            version,
            caps,
        })
    }
}

/// One game as `LIST_REPLY` announces it. `sha256` is over the whole payload file (the exact byte
/// stream `GET` serves); it is `None` when the server could not read the file at scan time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameEntry {
    pub title_id: String,
    pub name: String,
    pub version: String,
    pub size: u64,
    pub sha256: Option<[u8; 32]>,
    /// Base file name of the served payload (`framework`, `game.nsp`, ...). Informative: `GET`
    /// addresses the game by title id.
    pub payload_name: String,
}

impl GameEntry {
    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        put_str(out, &self.title_id)?;
        put_str(out, &self.name)?;
        put_str(out, &self.version)?;
        put_str(out, &self.payload_name)?;
        out.extend_from_slice(&self.size.to_le_bytes());
        put_sha(out, self.sha256);
        Ok(())
    }

    pub fn decode(r: &mut Reader<'_>) -> Result<GameEntry> {
        let title_id = r.string()?;
        let name = r.string()?;
        let version = r.string()?;
        let payload_name = r.string()?;
        let size = r.u64()?;
        let sha256 = get_sha(r)?;
        Ok(GameEntry {
            title_id,
            name,
            version,
            size,
            sha256,
            payload_name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListReply {
    pub games: Vec<GameEntry>,
}

impl ListReply {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.games.len() > MAX_LIST_ENTRIES {
            return Err(Error::Protocol(format!(
                "{} games exceeds the {MAX_LIST_ENTRIES}-entry cap",
                self.games.len()
            )));
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(self.games.len() as u32).to_le_bytes());
        for g in &self.games {
            g.encode_into(&mut out)?;
        }
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<ListReply> {
        let mut r = Reader::new(b);
        let n = r.u32()? as usize;
        if n > MAX_LIST_ENTRIES {
            return Err(Error::Protocol(format!(
                "{n} games exceeds the {MAX_LIST_ENTRIES}-entry cap"
            )));
        }
        let mut games = Vec::with_capacity(n);
        for _ in 0..n {
            games.push(GameEntry::decode(&mut r)?);
        }
        r.finish()?;
        Ok(ListReply { games })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetRequest {
    pub title_id: String,
    pub offset: u64,
    /// Bytes wanted from `offset`; `0` means "to end of file" (the server still caps one request
    /// at its `max_range`).
    pub length: u64,
}

impl GetRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        put_str(&mut out, &self.title_id)?;
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(&self.length.to_le_bytes());
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<GetRequest> {
        let mut r = Reader::new(b);
        let title_id = r.string()?;
        let offset = r.u64()?;
        let length = r.u64()?;
        r.finish()?;
        Ok(GetRequest {
            title_id,
            offset,
            length,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Data {
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// Borrowed view of a decoded `DATA` payload (zero-copy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRef<'a> {
    pub offset: u64,
    pub bytes: &'a [u8],
}

impl Data {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.bytes.is_empty() || self.bytes.len() > MAX_DATA_BYTES {
            return Err(Error::Protocol(format!(
                "DATA payload of {} bytes is outside 1..={MAX_DATA_BYTES}",
                self.bytes.len()
            )));
        }
        let mut out = Vec::with_capacity(8 + self.bytes.len());
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        Ok(out)
    }

    /// Zero-copy decode of a `DATA` payload, borrowing the bytes directly from `b`.
    pub fn decode_ref(b: &[u8]) -> Result<DataRef<'_>> {
        let mut r = Reader::new(b);
        let offset = r.u64()?;
        let bytes = r.rest();
        if bytes.is_empty() {
            return Err(Error::Protocol("empty DATA payload".into()));
        }
        if bytes.len() > MAX_DATA_BYTES {
            return Err(Error::Protocol(format!(
                "DATA payload of {} bytes exceeds {MAX_DATA_BYTES}",
                bytes.len()
            )));
        }
        Ok(DataRef { offset, bytes })
    }

    pub fn decode(b: &[u8]) -> Result<Data> {
        let d = Self::decode_ref(b)?;
        Ok(Data {
            offset: d.offset,
            bytes: d.bytes.to_vec(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct End {
    /// `true` when `offset + bytes` reached the end of the file.
    pub complete: bool,
    /// `true` when this `END` closes the transfer the client asked for (`GET` length satisfied or
    /// EOF). Today `complete` and `eof` have the same value; both are carried so a future
    /// range-satisfied-but-not-EOF answer needs no version bump.
    pub eof: bool,
    pub bytes: u64,
    pub total: u64,
    pub sha256: Option<[u8; 32]>,
}

impl End {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(22);
        out.push(self.complete as u8);
        out.push(self.eof as u8);
        out.extend_from_slice(&self.bytes.to_le_bytes());
        out.extend_from_slice(&self.total.to_le_bytes());
        put_sha(&mut out, self.sha256);
        out
    }

    pub fn decode(b: &[u8]) -> Result<End> {
        let mut r = Reader::new(b);
        let complete = match r.u8()? {
            0 => false,
            1 => true,
            v => return Err(Error::Protocol(format!("invalid complete byte {v}"))),
        };
        let eof = match r.u8()? {
            0 => false,
            1 => true,
            v => return Err(Error::Protocol(format!("invalid eof byte {v}"))),
        };
        let bytes = r.u64()?;
        let total = r.u64()?;
        let sha256 = get_sha(&mut r)?;
        r.finish()?;
        Ok(End {
            complete,
            eof,
            bytes,
            total,
            sha256,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorMessage {
    pub code: u16,
    pub message: String,
}

pub const ERR_BAD_REQUEST: u16 = 1;
pub const ERR_NOT_FOUND: u16 = 2;
pub const ERR_RANGE: u16 = 3;
pub const ERR_INTERNAL: u16 = 4;

impl ErrorMessage {
    pub fn new(code: u16, message: impl Into<String>) -> ErrorMessage {
        ErrorMessage {
            code,
            message: message.into(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.code.to_le_bytes());
        put_str(&mut out, &self.message)?;
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<ErrorMessage> {
        let mut r = Reader::new(b);
        let code = r.u16()?;
        let message = r.string()?;
        r.finish()?;
        Ok(ErrorMessage { code, message })
    }
}

// -------------------------------------------------------------------------------------------
// Frame builders
// -------------------------------------------------------------------------------------------

impl Frame {
    pub fn hello(h: &Hello) -> Result<Frame> {
        Frame::new(Kind::Hello, h.encode()?)
    }

    pub fn hello_ack(h: &Hello) -> Result<Frame> {
        Frame::new(Kind::HelloAck, h.encode()?)
    }

    pub fn list() -> Frame {
        Frame {
            kind: Kind::List,
            flags: 0,
            payload: Vec::new(),
        }
    }

    pub fn list_reply(l: &ListReply) -> Result<Frame> {
        Frame::new(Kind::ListReply, l.encode()?)
    }

    pub fn get(g: &GetRequest) -> Result<Frame> {
        Frame::new(Kind::Get, g.encode()?)
    }

    pub fn data(offset: u64, bytes: &[u8]) -> Result<Frame> {
        if bytes.is_empty() || bytes.len() > MAX_DATA_BYTES {
            return Err(Error::Protocol(format!(
                "DATA payload of {} bytes is outside 1..={MAX_DATA_BYTES}",
                bytes.len()
            )));
        }
        let mut payload = Vec::with_capacity(8 + bytes.len());
        payload.extend_from_slice(&offset.to_le_bytes());
        payload.extend_from_slice(bytes);
        Frame::new(Kind::Data, payload)
    }

    pub fn end(e: &End) -> Result<Frame> {
        Frame::new(Kind::End, e.encode())
    }

    pub fn error(code: u16, message: impl Into<String>) -> Result<Frame> {
        Frame::new(Kind::Error, ErrorMessage::new(code, message).encode()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry() -> GameEntry {
        GameEntry {
            title_id: "0100AAAAAAAAAAAA".into(),
            name: "Game A".into(),
            version: "1.2.3".into(),
            size: 5 * 1024 * 1024,
            sha256: Some([7u8; 32]),
            payload_name: "framework".into(),
        }
    }

    #[test]
    fn crc_and_header_layout_are_fixed() {
        let f = Frame::list();
        let b = f.encode();
        assert_eq!(&b[0..8], b"IBFL0001");
        assert_eq!(b[8], 3);
        assert_eq!(u16::from_le_bytes([b[10], b[11]]), 1);
        assert_eq!(u32::from_le_bytes([b[12], b[13], b[14], b[15]]), 0);
        assert_eq!(u32::from_le_bytes([b[16], b[17], b[18], b[19]]), crc32(&[]));
        assert_eq!(b.len(), HEADER_LEN);
    }

    #[test]
    fn every_message_round_trips_through_a_frame() {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let hello = Hello {
            name: "mac".into(),
            version: "0.1.0".into(),
            caps: CAPS,
        };
        Frame::hello(&hello).unwrap().write_to(&mut cursor).unwrap();
        let h = ListReply {
            games: vec![sample_entry(), sample_entry()],
        };
        Frame::list_reply(&h)
            .unwrap()
            .write_to(&mut cursor)
            .unwrap();
        let g = GetRequest {
            title_id: "0100AAAAAAAAAAAA".into(),
            offset: 1234,
            length: CHUNK_SIZE,
        };
        Frame::get(&g).unwrap().write_to(&mut cursor).unwrap();
        Frame::data(4096, &[9u8; 1000])
            .unwrap()
            .write_to(&mut cursor)
            .unwrap();
        let end = End {
            complete: true,
            eof: true,
            bytes: 1000,
            total: 5000,
            sha256: Some([3u8; 32]),
        };
        Frame::end(&end).unwrap().write_to(&mut cursor).unwrap();
        Frame::error(ERR_NOT_FOUND, "nope")
            .unwrap()
            .write_to(&mut cursor)
            .unwrap();

        cursor.set_position(0);
        assert_eq!(Frame::read_from(&mut cursor).unwrap().kind, Kind::Hello);
        let f = Frame::read_from(&mut cursor).unwrap();
        assert_eq!(ListReply::decode(&f.payload).unwrap(), h);
        let f = Frame::read_from(&mut cursor).unwrap();
        assert_eq!(GetRequest::decode(&f.payload).unwrap(), g);
        let f = Frame::read_from(&mut cursor).unwrap();
        assert_eq!(Data::decode(&f.payload).unwrap().bytes, vec![9u8; 1000]);
        let f = Frame::read_from(&mut cursor).unwrap();
        assert_eq!(End::decode(&f.payload).unwrap(), end);
        let f = Frame::read_from(&mut cursor).unwrap();
        assert_eq!(ErrorMessage::decode(&f.payload).unwrap().message, "nope");
        assert!(matches!(Frame::read_from(&mut cursor), Err(Error::Closed)));
    }

    #[test]
    fn bad_magic_is_refused() {
        let mut b = Frame::list().encode();
        b[0] = b'X';
        let e = Frame::read_from(&mut std::io::Cursor::new(b)).unwrap_err();
        assert!(matches!(e, Error::BadMagic(_)));
    }

    #[test]
    fn wrong_version_and_kind_are_refused() {
        let mut b = Frame::list().encode();
        b[10] = 9;
        assert!(matches!(
            Frame::read_from(&mut std::io::Cursor::new(b)),
            Err(Error::UnsupportedVersion(9))
        ));
        let mut b = Frame::list().encode();
        b[8] = 200;
        assert!(matches!(
            Frame::read_from(&mut std::io::Cursor::new(b)),
            Err(Error::UnknownKind(200))
        ));
    }

    #[test]
    fn the_retired_shader_forge_kinds_and_cap_stay_unused() {
        // kinds 9 / 10 (SHADER_JOB / SHADER_RESULT, removed) are refused, never decoded as something else
        for k in RETIRED_KINDS {
            assert_eq!(Kind::from_u8(k), None);
            let mut b = Frame::list().encode();
            b[8] = k;
            assert!(matches!(
                Frame::read_from(&mut std::io::Cursor::new(b)),
                Err(Error::UnknownKind(got)) if got == k
            ));
        }
        for v in 0..=u8::MAX {
            if let Some(kind) = Kind::from_u8(v) {
                assert_eq!(kind as u8, v);
                assert!(!RETIRED_KINDS.contains(&v), "{kind:?}");
            }
        }
        assert_eq!(CAPS & RETIRED_CAPS, 0);
        assert_eq!(CAP_RANGE & RETIRED_CAPS, 0);
        assert_eq!(CAP_SHA256 & RETIRED_CAPS, 0);
        assert_eq!(CAP_RESUME & RETIRED_CAPS, 0);
    }

    #[test]
    fn a_big_frame_of_any_kind_is_refused_from_the_header() {
        // an 8 MiB HELLO / LIST / DATA header is refused before any payload is read (the reader holds only the header)
        for kind in [Kind::Hello, Kind::List, Kind::Get, Kind::Data, Kind::Error] {
            let mut b = Frame::new(kind, vec![]).unwrap().encode();
            b[12..16].copy_from_slice(&((MAX_FRAME_PAYLOAD as u32) + 1).to_le_bytes());
            let e = Frame::read_from(&mut std::io::Cursor::new(b)).unwrap_err();
            assert!(
                matches!(e, Error::FrameTooLarge { max, .. } if max == MAX_FRAME_PAYLOAD),
                "{kind:?}: {e:?}"
            );
            assert!(Frame::new(kind, vec![0u8; MAX_FRAME_PAYLOAD + 1]).is_err());
            assert!(Frame::new(kind, vec![0u8; MAX_FRAME_PAYLOAD]).is_ok());
        }
        // a declared 1 MiB with nothing behind it is a closed connection, not a megabyte of zeros kept
        let mut b = Frame::new(Kind::List, vec![]).unwrap().encode();
        b[12..16].copy_from_slice(&(MAX_FRAME_PAYLOAD as u32).to_le_bytes());
        let e = Frame::read_from(&mut std::io::Cursor::new(b)).unwrap_err();
        assert!(matches!(e, Error::Closed), "{e:?}");
    }

    #[test]
    fn oversized_declared_length_is_refused_from_the_header() {
        let mut b = Frame::list().encode();
        b[12..16].copy_from_slice(&((MAX_FRAME_PAYLOAD as u32) + 1).to_le_bytes());
        let e = Frame::read_from(&mut std::io::Cursor::new(b)).unwrap_err();
        assert!(matches!(e, Error::FrameTooLarge { .. }), "{e:?}");
    }

    #[test]
    fn bad_crc_is_refused_before_decoding() {
        let mut b = Frame::new(Kind::List, b"garbage".to_vec())
            .unwrap()
            .encode();
        b[16] ^= 0xFF;
        let e = Frame::read_from(&mut std::io::Cursor::new(b)).unwrap_err();
        assert!(matches!(e, Error::CrcMismatch { .. }), "{e:?}");
    }

    #[test]
    fn truncated_payload_is_closed_not_panicking() {
        let b = Frame::new(Kind::List, vec![0u8; 32]).unwrap().encode();
        let cut = &b[..b.len() - 3];
        let e = Frame::read_from(&mut std::io::Cursor::new(cut.to_vec())).unwrap_err();
        assert!(matches!(e, Error::Closed), "{e:?}");
    }

    #[test]
    fn hostile_payloads_are_protocol_errors() {
        assert!(ListReply::decode(&[0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(GetRequest::decode(&[1, 0]).is_err());
        assert!(Data::decode(&[0u8; 8]).is_err(), "empty DATA");
        let mut trailing = Vec::new();
        sample_entry().encode_into(&mut trailing).unwrap();
        trailing.push(0xAA);
        let mut r = Reader::new(&trailing);
        let _ = GameEntry::decode(&mut r).unwrap();
        assert!(r.finish().is_err());
    }

    #[test]
    fn a_frame_over_the_cap_cannot_be_built() {
        let e = Frame::new(Kind::List, vec![0u8; MAX_FRAME_PAYLOAD + 1]).unwrap_err();
        assert!(matches!(e, Error::FrameTooLarge { .. }));
    }

    #[test]
    fn a_data_frame_never_exceeds_256_kib() {
        assert!(
            Data {
                offset: 0,
                bytes: vec![0u8; MAX_DATA_BYTES]
            }
            .encode()
            .is_ok()
        );
        assert!(
            Data {
                offset: 0,
                bytes: vec![0u8; MAX_DATA_BYTES + 1]
            }
            .encode()
            .is_err()
        );
    }

    #[test]
    fn write_data_and_read_into_reuse_buffer_and_match_wire_format() {
        let payload = vec![0x5Au8; MAX_DATA_BYTES];
        let expected = Frame::data(0x1234_5678, &payload).unwrap().encode();
        let mut wire = Vec::new();
        Frame::write_data(&mut wire, 0x1234_5678, &payload).unwrap();
        assert_eq!(wire, expected);

        // Two back-to-back DATA frames read into the same buffer without reallocating after the first.
        let mut stream = Vec::with_capacity(wire.len() * 2);
        stream.extend_from_slice(&wire);
        Frame::write_data(&mut stream, 0x1234_5678 + MAX_DATA_BYTES as u64, &payload).unwrap();

        let mut cursor = std::io::Cursor::new(stream);
        let mut buf = Vec::new();
        let (k1, _) = Frame::read_into(&mut cursor, &mut buf).unwrap();
        assert_eq!(k1, Kind::Data);
        let d1 = Data::decode_ref(&buf).unwrap();
        assert_eq!(d1.offset, 0x1234_5678);
        assert_eq!(d1.bytes, payload.as_slice());

        let ptr_after_first = buf.as_ptr();
        let cap_after_first = buf.capacity();
        let (k2, _) = Frame::read_into(&mut cursor, &mut buf).unwrap();
        assert_eq!(k2, Kind::Data);
        assert_eq!(buf.as_ptr(), ptr_after_first);
        assert_eq!(buf.capacity(), cap_after_first);
        let d2 = Data::decode_ref(&buf).unwrap();
        assert_eq!(d2.offset, 0x1234_5678 + MAX_DATA_BYTES as u64);
        assert_eq!(d2.bytes, payload.as_slice());
    }
}
