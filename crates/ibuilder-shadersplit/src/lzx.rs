//! XNB LZX decompressor (`ContentCompressedLzx = 0x80`), ported from `dm/gfx/tools/shader_split.py`.
//! CHMLib / cabextract-style LZX with 2^16 window inside MonoGame `LzxDecoderStream` framing.

use crate::bytes::*;
use crate::error::{Failure, Res};

const LZX_EXTRA: [u8; 50] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14, 15, 15, 16, 16, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17,
];
const LZX_BASE: [u32; 52] = [
    0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536,
    2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576, 32768, 49152, 65536, 98304, 131072, 196608,
    262144, 393216, 524288, 655360, 786432, 917504, 1048576, 1179648, 1310720, 1441792, 1572864,
    1703936, 1835008, 1966080, 2097152, 0,
];
const MAX_XNB_OUT: usize = 1 << 30;

fn lzx_err(msg: impl Into<String>) -> Failure {
    Failure::Red(format!("LzxError: {}", msg.into()))
}

fn lzx_table(nsyms: usize, nbits: usize, length: &[u8]) -> Res<Vec<u32>> {
    let mut table = vec![0u32; (1usize << nbits) + nsyms * 2];
    let (mut pos, mut bit_num, mut table_mask) = (0usize, 1usize, 1usize << nbits);
    let mut bit_mask = table_mask >> 1;
    let mut next_symbol = bit_mask;
    while bit_num <= nbits {
        for (sym, &len) in length.iter().enumerate().take(nsyms) {
            if len as usize == bit_num {
                let leaf = pos;
                pos += bit_mask;
                if pos > table_mask {
                    return Err(lzx_err("decode table overrun"));
                }
                for slot in &mut table[leaf..pos] {
                    *slot = sym as u32;
                }
            }
        }
        bit_mask >>= 1;
        bit_num += 1;
    }
    if pos != table_mask {
        for slot in &mut table[pos..table_mask] {
            *slot = 0;
        }
        pos <<= 16;
        table_mask <<= 16;
        bit_mask = 1 << 15;
        while bit_num <= 16 {
            for (sym, &len) in length.iter().enumerate().take(nsyms) {
                if len as usize == bit_num {
                    let mut leaf = pos >> 16;
                    for fill in 0..(bit_num - nbits) {
                        if table[leaf] == 0 {
                            if (next_symbol << 1) + 1 >= table.len() {
                                return Err(lzx_err("decode table overflow"));
                            }
                            table[next_symbol << 1] = 0;
                            table[(next_symbol << 1) + 1] = 0;
                            table[leaf] = next_symbol as u32;
                            next_symbol += 1;
                        }
                        leaf = (table[leaf] as usize) << 1;
                        if ((pos >> (15 - fill)) & 1) != 0 {
                            leaf += 1;
                        }
                    }
                    if leaf >= table.len() {
                        return Err(lzx_err("decode table overflow"));
                    }
                    table[leaf] = sym as u32;
                    pos += bit_mask;
                    if pos > table_mask {
                        return Err(lzx_err("decode table overflow"));
                    }
                }
            }
            bit_mask >>= 1;
            bit_num += 1;
        }
    }
    if pos != table_mask && length[..nsyms].iter().any(|&x| x != 0) {
        return Err(lzx_err("a bad or incomplete huffman table"));
    }
    Ok(table)
}

struct LzxState {
    window_size: usize,
    window: Vec<u8>,
    posn: usize,
    r0: usize,
    r1: usize,
    r2: usize,
    main_elements: usize,
    header_read: bool,
    block_type: u32,
    block_length: usize,
    block_remaining: usize,
    intel_filesize: i64,
    intel_curpos: i64,
    intel_started: bool,
    frames_read: usize,
    main_len: Vec<u8>,
    length_len: Vec<u8>,
    main_tbl: Vec<u32>,
    length_tbl: Vec<u32>,
    al_len: [u8; 8],
    al_tbl: Vec<u32>,
    ip: usize,
    bb: u64,
    bl: usize,
}

impl LzxState {
    fn new(window_bits: usize) -> Self {
        let window_size = 1usize << window_bits;
        Self {
            window_size,
            window: vec![0u8; window_size],
            posn: 0,
            r0: 1,
            r1: 1,
            r2: 1,
            main_elements: 256 + ((window_bits << 1) << 3),
            header_read: false,
            block_type: 0,
            block_length: 0,
            block_remaining: 0,
            intel_filesize: 0,
            intel_curpos: 0,
            intel_started: false,
            frames_read: 0,
            main_len: vec![0u8; 256 + 50 * 8 + 64],
            length_len: vec![0u8; 249 + 1 + 64],
            main_tbl: Vec::new(),
            length_tbl: Vec::new(),
            al_len: [0u8; 8],
            al_tbl: Vec::new(),
            ip: 0,
            bb: 0,
            bl: 0,
        }
    }

    fn ensure(&mut self, src: &[u8], n: usize) {
        while self.bl < n {
            let word = if self.ip + 1 < src.len() {
                (src[self.ip] as u64) | ((src[self.ip + 1] as u64) << 8)
            } else {
                0
            };
            self.bb = (self.bb << 16) | word;
            self.bl += 16;
            self.ip += 2;
        }
    }

    fn remove(&mut self, n: usize) {
        self.bl -= n;
        if self.bl == 0 {
            self.bb = 0;
        } else if self.bl < 64 {
            self.bb &= (1u64 << self.bl) - 1;
        }
    }

    fn read(&mut self, src: &[u8], n: usize) -> u32 {
        if n == 0 {
            return 0;
        }
        self.ensure(src, n);
        let v = (self.bb >> (self.bl - n)) as u32;
        self.remove(n);
        v
    }

    fn huffsym(
        &mut self,
        src: &[u8],
        table: &[u32],
        nbits: usize,
        maxsyms: usize,
        lens: &[u8],
    ) -> Res<usize> {
        if table.is_empty() {
            return Err(lzx_err("empty huffman table"));
        }
        self.ensure(src, 16);
        let idx = (self.bb >> (self.bl - nbits)) as usize;
        let mut i = *table
            .get(idx)
            .ok_or_else(|| lzx_err("huffman lookup out of range"))? as usize;
        if i >= maxsyms {
            let mut k = 0usize;
            loop {
                if self.bl < nbits + 1 + k {
                    return Err(lzx_err("a huffman code longer than the bitstream"));
                }
                let bit = ((self.bb >> (self.bl - nbits - 1 - k)) & 1) as usize;
                i = (i << 1) | bit;
                k += 1;
                i = *table
                    .get(i)
                    .ok_or_else(|| lzx_err("huffman lookup out of range"))?
                    as usize;
                if i < maxsyms {
                    break;
                }
            }
        }
        let bits = *lens
            .get(i)
            .ok_or_else(|| lzx_err("huffman symbol out of range"))? as usize;
        if bits == 0 || bits > self.bl {
            return Err(lzx_err("invalid huffman code length"));
        }
        self.remove(bits);
        Ok(i)
    }

    fn read_lens(&mut self, src: &[u8], lens: &mut [u8], first: usize, last: usize) -> Res<()> {
        let mut pre_len = [0u8; 20];
        for slot in &mut pre_len {
            *slot = self.read(src, 4) as u8;
        }
        let pre = lzx_table(20, 6, &pre_len)?;
        let mut x = first;
        while x < last {
            let z = self.huffsym(src, &pre, 6, 20, &pre_len)?;
            if z == 17 {
                let y = self.read(src, 4) as usize + 4;
                for _ in 0..y {
                    if x >= last {
                        return Err(lzx_err("code length overrun"));
                    }
                    lens[x] = 0;
                    x += 1;
                }
            } else if z == 18 {
                let y = self.read(src, 5) as usize + 20;
                for _ in 0..y {
                    if x >= last {
                        return Err(lzx_err("code length overrun"));
                    }
                    lens[x] = 0;
                    x += 1;
                }
            } else if z == 19 {
                let y = self.read(src, 1) as usize + 4;
                let z2 = self.huffsym(src, &pre, 6, 20, &pre_len)? as i32;
                let mut v = lens[x] as i32 - z2;
                if v < 0 {
                    v += 17;
                }
                for _ in 0..y {
                    if x >= last {
                        return Err(lzx_err("code length overrun"));
                    }
                    lens[x] = v as u8;
                    x += 1;
                }
            } else {
                let mut v = lens[x] as i32 - z as i32;
                if v < 0 {
                    v += 17;
                }
                lens[x] = v as u8;
                x += 1;
            }
        }
        Ok(())
    }

    fn decompress(&mut self, src: &[u8], outlen: usize) -> Res<Vec<u8>> {
        if outlen > self.window_size {
            return Err(lzx_err("frame exceeds window size"));
        }
        self.ip = 0;
        self.bb = 0;
        self.bl = 0;
        let mut togo = outlen;
        if !self.header_read {
            if self.read(src, 1) != 0 {
                let hi = self.read(src, 16) as i64;
                let lo = self.read(src, 16) as i64;
                self.intel_filesize = (hi << 16) | lo;
            }
            self.header_read = true;
        }
        while togo > 0 {
            if self.block_remaining == 0 {
                if self.block_type == 3 {
                    if (self.block_length & 1) != 0 {
                        self.ip += 1;
                    }
                    self.bb = 0;
                    self.bl = 0;
                }
                self.block_type = self.read(src, 3);
                self.block_length =
                    ((self.read(src, 16) as usize) << 8) | (self.read(src, 8) as usize);
                if self.block_length == 0 {
                    return Err(lzx_err("zero-length LZX block"));
                }
                self.block_remaining = self.block_length;
                if self.block_type == 2 {
                    for idx in 0..8 {
                        self.al_len[idx] = self.read(src, 3) as u8;
                    }
                    self.al_tbl = lzx_table(8, 7, &self.al_len)?;
                }
                if self.block_type == 1 || self.block_type == 2 {
                    let mut ml = std::mem::take(&mut self.main_len);
                    self.read_lens(src, &mut ml, 0, 256)?;
                    self.read_lens(src, &mut ml, 256, self.main_elements)?;
                    self.main_tbl = lzx_table(256 + 50 * 8, 12, &ml)?;
                    if ml[0xE8] != 0 {
                        self.intel_started = true;
                    }
                    self.main_len = ml;
                    let mut ll = std::mem::take(&mut self.length_len);
                    self.read_lens(src, &mut ll, 0, 249)?;
                    self.length_tbl = lzx_table(249 + 1, 12, &ll)?;
                    self.length_len = ll;
                } else if self.block_type == 3 {
                    self.intel_started = true;
                    self.ensure(src, 16);
                    if self.bl > 16 {
                        self.ip = self.ip.saturating_sub(2);
                    }
                    if self.ip + 12 > src.len() {
                        return Err(lzx_err("the block ended early"));
                    }
                    self.r0 = u32le(src, self.ip)? as usize;
                    self.r1 = u32le(src, self.ip + 4)? as usize;
                    self.r2 = u32le(src, self.ip + 8)? as usize;
                    self.ip += 12;
                } else {
                    return Err(lzx_err(format!("block type {}", self.block_type)));
                }
            }
            if self.ip > src.len() && (self.ip > src.len() + 2 || self.bl < 16) {
                return Err(lzx_err("the block ended early"));
            }
            let mut this_run = self.block_remaining.min(togo);
            togo -= this_run;
            self.block_remaining -= this_run;
            self.posn &= self.window_size - 1;
            if self.posn + this_run > self.window_size {
                return Err(lzx_err("a run straddles the window"));
            }
            let mut posn = self.posn;
            if self.block_type == 3 {
                if self.ip + this_run > src.len() {
                    return Err(lzx_err("the uncompressed block runs past the block"));
                }
                self.window[posn..posn + this_run]
                    .copy_from_slice(&src[self.ip..self.ip + this_run]);
                self.ip += this_run;
                posn += this_run;
            } else {
                while this_run > 0 {
                    let main_tbl = std::mem::take(&mut self.main_tbl);
                    let main_len = std::mem::take(&mut self.main_len);
                    let main_el_res = self.huffsym(src, &main_tbl, 12, 256 + 50 * 8, &main_len);
                    self.main_tbl = main_tbl;
                    self.main_len = main_len;
                    let mut main_element = main_el_res?;
                    if main_element < 256 {
                        self.window[posn] = main_element as u8;
                        posn += 1;
                        this_run -= 1;
                        continue;
                    }
                    main_element -= 256;
                    let mut match_length = main_element & 7;
                    if match_length == 7 {
                        let len_tbl = std::mem::take(&mut self.length_tbl);
                        let len_len = std::mem::take(&mut self.length_len);
                        let extra_len = self.huffsym(src, &len_tbl, 12, 249 + 1, &len_len);
                        self.length_tbl = len_tbl;
                        self.length_len = len_len;
                        match_length += extra_len?;
                    }
                    match_length += 2;
                    let mut match_offset = main_element >> 3;
                    if match_offset > 2 {
                        if match_offset >= LZX_EXTRA.len() {
                            return Err(lzx_err("invalid match offset slot"));
                        }
                        if self.block_type == 2 {
                            let mut extra = LZX_EXTRA[match_offset] as usize;
                            let mut mo = (LZX_BASE[match_offset] - 2) as usize;
                            if extra > 3 {
                                extra -= 3;
                                let r = (self.read(src, extra) as usize) << 3;
                                let al_tbl = std::mem::take(&mut self.al_tbl);
                                let al_len = self.al_len;
                                let a = self.huffsym(src, &al_tbl, 7, 8, &al_len);
                                self.al_tbl = al_tbl;
                                mo += r + a?;
                            } else if extra == 3 {
                                let al_tbl = std::mem::take(&mut self.al_tbl);
                                let al_len = self.al_len;
                                let a = self.huffsym(src, &al_tbl, 7, 8, &al_len);
                                self.al_tbl = al_tbl;
                                mo += a?;
                            } else if extra > 0 {
                                mo += self.read(src, extra) as usize;
                            } else {
                                mo = 1;
                            }
                            match_offset = mo;
                        } else if match_offset != 3 {
                            match_offset = (LZX_BASE[match_offset] - 2) as usize
                                + self.read(src, LZX_EXTRA[match_offset] as usize) as usize;
                        } else {
                            match_offset = 1;
                        }
                        self.r2 = self.r1;
                        self.r1 = self.r0;
                        self.r0 = match_offset;
                    } else if match_offset == 0 {
                        match_offset = self.r0;
                    } else if match_offset == 1 {
                        match_offset = self.r1;
                        self.r1 = self.r0;
                        self.r0 = match_offset;
                    } else {
                        match_offset = self.r2;
                        self.r2 = self.r0;
                        self.r0 = match_offset;
                    }
                    posn += match_length;
                    if posn > self.window_size || match_length > this_run {
                        return Err(lzx_err("a match overruns the window"));
                    }
                    this_run -= match_length;
                    let mut msrc = posn as isize - match_length as isize - match_offset as isize;
                    if msrc < 0 {
                        msrc += self.window_size as isize;
                    }
                    if msrc < 0 {
                        return Err(lzx_err("invalid match source"));
                    }
                    let msrc_u = msrc as usize;
                    if match_offset >= match_length && msrc_u + match_length <= self.window_size {
                        self.window
                            .copy_within(msrc_u..msrc_u + match_length, posn - match_length);
                    } else {
                        let dst = posn - match_length;
                        for i in 0..match_length {
                            self.window[dst + i] = self.window[(msrc_u + i) % self.window_size];
                        }
                    }
                }
            }
            self.posn = posn;
        }
        let mut out = vec![0u8; outlen];
        if self.posn >= outlen {
            out.copy_from_slice(&self.window[self.posn - outlen..self.posn]);
        } else {
            let head = outlen - self.posn;
            out[..head].copy_from_slice(&self.window[self.window_size - head..self.window_size]);
            out[head..].copy_from_slice(&self.window[..self.posn]);
        }
        self.frames_read += 1;
        if self.frames_read <= 32768 && self.intel_filesize != 0 {
            if outlen <= 10 || !self.intel_started {
                self.intel_curpos += outlen as i64;
            } else {
                let mut curpos = self.intel_curpos;
                let filesize = self.intel_filesize;
                let mut pos = 0usize;
                let limit = outlen - 10;
                self.intel_curpos = curpos + outlen as i64;
                while pos < limit {
                    let b = out[pos];
                    pos += 1;
                    if b != 0xE8 {
                        curpos += 1;
                        continue;
                    }
                    let abs_off = i32le(&out, pos)? as i64;
                    if -curpos <= abs_off && abs_off < filesize {
                        let rel_off = if abs_off >= 0 {
                            abs_off - curpos
                        } else {
                            abs_off + filesize
                        };
                        out[pos..pos + 4].copy_from_slice(&(rel_off as u32).to_le_bytes());
                    }
                    pos += 4;
                    curpos += 5;
                }
            }
        }
        Ok(out)
    }
}

/// Decompress XNB `ContentCompressedLzx` body (`d[14..file_size]`) to `dec_size` bytes (or first block only).
pub fn xnb_lzx_decompress(body: &[u8], dec_size: usize, first_block: bool) -> Res<Vec<u8>> {
    if dec_size > MAX_XNB_OUT {
        return Err(lzx_err("XNB decompressed size exceeds limit"));
    }
    let mut st = LzxState::new(16);
    let mut out = Vec::with_capacity(if first_block { 0x8000 } else { dec_size });
    let mut p = 0usize;
    while out.len() < dec_size {
        let hi = *body
            .get(p)
            .ok_or_else(|| lzx_err("truncated XNB LZX frame header"))?;
        p += 1;
        let (dst_size, src_size) = if hi == 0xFF {
            if p + 4 > body.len() {
                return Err(lzx_err("truncated XNB LZX frame header"));
            }
            let d = ((body[p] as usize) << 8) | (body[p + 1] as usize);
            let s = ((body[p + 2] as usize) << 8) | (body[p + 3] as usize);
            p += 4;
            (d, s)
        } else {
            let lo = *body
                .get(p)
                .ok_or_else(|| lzx_err("truncated XNB LZX frame header"))?;
            p += 1;
            (0x8000usize, ((hi as usize) << 8) | (lo as usize))
        };
        if src_size == 0 || dst_size == 0 {
            break;
        }
        if p + src_size > body.len() {
            return Err(lzx_err("truncated XNB LZX frame payload"));
        }
        let chunk = st.decompress(&body[p..p + src_size], dst_size)?;
        out.extend_from_slice(&chunk);
        p += src_size;
        if first_block {
            break;
        }
    }
    Ok(out)
}
