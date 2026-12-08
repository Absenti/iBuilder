//! Pure-Rust BZip2 decoder (for ZIP method 12 members): BWT + MTF + RLE1/RLE2 + canonical Huffman + CRC-32.

const MAX_BZIP2_OUT: usize = 1 << 30; // 1 GiB cap

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, String> {
        while self.bit_cnt < n {
            if self.byte_pos >= self.data.len() {
                return Err("bzip2: unexpected end of stream".into());
            }
            self.bit_buf = (self.bit_buf << 8) | (self.data[self.byte_pos] as u64);
            self.byte_pos += 1;
            self.bit_cnt += 8;
        }
        self.bit_cnt -= n;
        let v = (self.bit_buf >> self.bit_cnt) as u32;
        if self.bit_cnt == 0 {
            self.bit_buf = 0;
        } else {
            self.bit_buf &= (1u64 << self.bit_cnt) - 1;
        }
        Ok(v)
    }

    fn read_bit(&mut self) -> Result<u32, String> {
        self.read_bits(1)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let hi = self.read_bits(16)?;
        let lo = self.read_bits(16)?;
        Ok((hi << 16) | lo)
    }
}

struct HuffTable {
    min_len: usize,
    max_len: usize,
    limit: [i32; 24],
    base: [i32; 24],
    perm: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut min_len = 23usize;
        let mut max_len = 0usize;
        for &l in lengths {
            let lu = l as usize;
            if lu > 20 {
                return Err("bzip2: Huffman code length > 20".into());
            }
            if lu > 0 {
                min_len = min_len.min(lu);
                max_len = max_len.max(lu);
            }
        }
        if max_len == 0 {
            return Err("bzip2: empty Huffman table".into());
        }
        let mut perm = vec![0u16; lengths.len()];
        let mut pp = 0usize;
        for len in min_len..=max_len {
            for (sym, &l) in lengths.iter().enumerate() {
                if l as usize == len {
                    perm[pp] = sym as u16;
                    pp += 1;
                }
            }
        }
        let mut base = [0i32; 24];
        let mut limit = [-1i32; 24];
        for &l in lengths {
            if l > 0 {
                base[l as usize + 1] += 1;
            }
        }
        for i in 1..24 {
            base[i] += base[i - 1];
        }
        let mut vec = 0i32;
        for i in min_len..=max_len {
            let nb = base[i + 1] - base[i];
            vec += nb;
            limit[i] = vec - 1;
            vec <<= 1;
        }
        for i in (min_len + 1)..=max_len {
            base[i] = ((limit[i - 1] + 1) << 1) - base[i];
        }
        Ok(Self {
            min_len,
            max_len,
            limit,
            base,
            perm,
        })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        let mut zn = self.min_len;
        let mut zvec = br.read_bits(zn as u8)? as i32;
        while zvec > self.limit[zn] {
            zn += 1;
            if zn > self.max_len {
                return Err("bzip2: invalid Huffman code".into());
            }
            let b = br.read_bit()? as i32;
            zvec = (zvec << 1) | b;
        }
        let idx = zvec - self.base[zn];
        if idx < 0 || (idx as usize) >= self.perm.len() {
            return Err("bzip2: Huffman index out of range".into());
        }
        Ok(self.perm[idx as usize])
    }
}

fn bzip2_crc_table() -> [u32; 256] {
    let mut tab = [0u32; 256];
    for (i, slot) in tab.iter_mut().enumerate() {
        let mut c = (i as u32) << 24;
        for _ in 0..8 {
            c = if (c & 0x8000_0000) != 0 {
                (c << 1) ^ 0x04c1_1db7
            } else {
                c << 1
            };
        }
        *slot = c;
    }
    tab
}

/// Decompress a BZip2 stream (`BZh1`..`BZh9`).
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 4 || &data[..3] != b"BZh" || !(b'1'..=b'9').contains(&data[3]) {
        return Err("bzip2: invalid stream header".into());
    }
    let block_size = (data[3] - b'0') as usize * 100_000;
    let mut br = BitReader::new(&data[4..]);
    let crc_tab = bzip2_crc_table();
    let mut stream_crc = 0u32;
    let mut out = Vec::new();

    loop {
        let m1 = br.read_bits(24)?;
        let m2 = br.read_bits(24)?;
        if m1 == 0x177245 && m2 == 0x385090 {
            let stored_crc = br.read_u32()?;
            if stored_crc != stream_crc {
                return Err("bzip2: stream CRC mismatch".into());
            }
            return Ok(out);
        }
        if m1 != 0x314159 || m2 != 0x265359 {
            return Err("bzip2: invalid block magic".into());
        }
        let block_crc = br.read_u32()?;
        let randomized = br.read_bit()?;
        if randomized != 0 {
            return Err("bzip2: randomized blocks are not supported".into());
        }
        let orig_ptr = br.read_bits(24)? as usize;

        // Symbol map (16-bit used groups)
        let in_use_16 = br.read_bits(16)?;
        let mut sym_map = [0u8; 256];
        let mut n_in_use = 0usize;
        for i in 0..16 {
            if (in_use_16 & (1 << (15 - i))) != 0 {
                let bits = br.read_bits(16)?;
                for j in 0..16 {
                    if (bits & (1 << (15 - j))) != 0 {
                        sym_map[n_in_use] = (i * 16 + j) as u8;
                        n_in_use += 1;
                    }
                }
            }
        }
        if n_in_use == 0 {
            return Err("bzip2: empty symbol map".into());
        }
        let alpha_size = n_in_use + 2;

        let n_groups = br.read_bits(3)? as usize;
        if !(2..=6).contains(&n_groups) {
            return Err("bzip2: invalid group count".into());
        }
        let n_selectors = br.read_bits(15)? as usize;
        if n_selectors == 0 {
            return Err("bzip2: zero selectors".into());
        }
        let mut selectors = Vec::with_capacity(n_selectors);
        let mut mtf_sel = [0u8, 1, 2, 3, 4, 5];
        for _ in 0..n_selectors {
            let mut j = 0usize;
            while br.read_bit()? != 0 {
                j += 1;
                if j >= n_groups {
                    return Err("bzip2: selector index out of range".into());
                }
            }
            let sel = mtf_sel[j];
            mtf_sel.copy_within(0..j, 1);
            mtf_sel[0] = sel;
            selectors.push(sel);
        }

        let mut tables = Vec::with_capacity(n_groups);
        for _ in 0..n_groups {
            let mut curr = br.read_bits(5)? as i32;
            let mut lengths = vec![0u8; alpha_size];
            for slot in &mut lengths {
                loop {
                    if !(1..=20).contains(&curr) {
                        return Err("bzip2: Huffman length out of range".into());
                    }
                    if br.read_bit()? == 0 {
                        break;
                    }
                    curr += if br.read_bit()? == 0 { 1 } else { -1 };
                }
                *slot = curr as u8;
            }
            tables.push(HuffTable::from_lengths(&lengths)?);
        }

        // Decode MTF + RLE2 into BWT buffer
        let mut mtf: Vec<u8> = (0..n_in_use).map(|i| i as u8).collect();
        let mut tt = Vec::new();
        let mut counts = [0usize; 256];
        let eob = (n_in_use + 1) as u16;
        let mut group_no = 0usize;
        let mut group_pos = 0usize;
        let mut cur_tbl = &tables[*selectors.first().ok_or("bzip2: no selectors")? as usize];

        let mut next_sym = |br: &mut BitReader<'_>| -> Result<u16, String> {
            if group_pos == 0 {
                if group_no >= selectors.len() {
                    return Err("bzip2: ran out of selectors".into());
                }
                cur_tbl = &tables[selectors[group_no] as usize];
                group_no += 1;
                group_pos = 50;
            }
            group_pos -= 1;
            cur_tbl.decode(br)
        };

        let mut sym = next_sym(&mut br)?;
        while sym != eob {
            if sym == 0 || sym == 1 {
                let mut run_len = 0usize;
                let mut weight = 1usize;
                while sym == 0 || sym == 1 {
                    let add = if sym == 0 {
                        weight
                    } else {
                        weight.checked_mul(2).ok_or("bzip2: RLE2 run overflow")?
                    };
                    run_len = run_len.checked_add(add).ok_or("bzip2: RLE2 run overflow")?;
                    if tt.len().saturating_add(run_len) > block_size {
                        return Err("bzip2: block overrun".into());
                    }
                    weight = weight.checked_shl(1).unwrap_or(usize::MAX);
                    sym = next_sym(&mut br)?;
                }
                let ch = sym_map[mtf[0] as usize];
                counts[ch as usize] += run_len;
                tt.resize(tt.len() + run_len, ch as u32);
            } else {
                let idx = (sym - 1) as usize;
                if idx >= mtf.len() {
                    return Err("bzip2: MTF index out of range".into());
                }
                let val = mtf[idx];
                mtf.copy_within(0..idx, 1);
                mtf[0] = val;
                let ch = sym_map[val as usize];
                if tt.len() >= block_size {
                    return Err("bzip2: block overrun".into());
                }
                counts[ch as usize] += 1;
                tt.push(ch as u32);
                sym = next_sym(&mut br)?;
            }
        }

        if orig_ptr >= tt.len() {
            return Err("bzip2: invalid orig_ptr".into());
        }

        // Inverse BWT
        let mut cftab = [0usize; 256];
        let mut sum = 0usize;
        for i in 0..256 {
            cftab[i] = sum;
            sum += counts[i];
        }
        for i in 0..tt.len() {
            let ch = (tt[i] & 0xff) as usize;
            tt[cftab[ch]] |= (i as u32) << 8;
            cftab[ch] += 1;
        }

        // RLE1 + block CRC
        let mut t_pos = tt[orig_ptr] >> 8;
        let mut bcrc = 0xffff_ffffu32;
        let mut left = tt.len();
        let mut prev = 0u8;
        let mut run = 0u8;
        while left > 0 {
            let v = tt[t_pos as usize];
            let ch = (v & 0xff) as u8;
            t_pos = v >> 8;
            left -= 1;

            if run == 4 {
                if out.len() + ch as usize > MAX_BZIP2_OUT {
                    return Err("bzip2: output exceeds 1 GiB".into());
                }
                for _ in 0..ch {
                    out.push(prev);
                    bcrc = (bcrc << 8) ^ crc_tab[((bcrc >> 24) ^ prev as u32) as usize];
                }
                run = 0;
            } else {
                if out.len() >= MAX_BZIP2_OUT {
                    return Err("bzip2: output exceeds 1 GiB".into());
                }
                out.push(ch);
                bcrc = (bcrc << 8) ^ crc_tab[((bcrc >> 24) ^ ch as u32) as usize];
                if ch == prev {
                    run += 1;
                } else {
                    prev = ch;
                    run = 1;
                }
            }
        }
        bcrc = !bcrc;
        if bcrc != block_crc {
            return Err("bzip2: block CRC mismatch".into());
        }
        stream_crc = ((stream_crc << 1) | (stream_crc >> 31)) ^ bcrc;
    }
}
