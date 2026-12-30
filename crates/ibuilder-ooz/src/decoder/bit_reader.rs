use crate::decoder::pointer::Pointer;
use crate::decoder::Core;
use crate::ooz::error::{ErrorContext, Res, WithContext};

pub struct BitReader<const SRC: u8> {
    /// |p| holds the current u8 and |p_end| the end of the buffer.
    pub p: Pointer<SRC>,
    pub p_end: Pointer<SRC>,
    /// Bits accumulated so far
    pub bits: u32,
    /// Next u8 will end up in the |bitpos| position in |bits|.
    pub bitpos: i32,
}

impl<const SRC: u8> ErrorContext for BitReader<SRC> {}

/// The longest offset codes can say more than an offset holds (`i32`): no stream an encoder wrote does, and in a damaged one the sum would wrap, or come back as a
/// distance of the other sign.
fn far_distance(d: u64) -> Res<u32> {
    ensure!(d <= i32::MAX as u64);
    Ok(d as u32)
}

pub struct BitReader2<const SRC: u8> {
    pub p: Pointer<SRC>,
    pub p_end: Pointer<SRC>,
    pub bitpos: u32,
}

impl<const SRC: u8> BitReader<SRC> {
    /// Read more bytes to make sure we always have at least 24 bits in |bits|.
    pub fn refill(&mut self, source: &Core) -> Res<()> {
        ensure!(self.bitpos <= 24);
        while self.bitpos > 0 {
            if self.p < self.p_end {
                self.bits |= (source.get_byte(self.p)? as u32) << self.bitpos;
            }
            self.bitpos -= 8;
            self.p += 1;
        }
        Ok(())
    }

    /// Read more bytes to make sure we always have at least 24 bits in |bits|,
    /// used when reading backwards.
    pub fn refill_backwards(&mut self, source: &Core) -> Res<()> {
        ensure!(self.bitpos <= 24);
        while self.bitpos > 0 {
            self.p -= 1;
            if self.p >= self.p_end {
                self.bits |= (source.get_byte(self.p)? as u32) << self.bitpos;
            }
            self.bitpos -= 8;
        }
        Ok(())
    }

    /// Refill bits then read a single bit.
    pub fn read_bit(&mut self, source: &Core) -> Res<bool> {
        self.refill(source).at(self)?;
        let r = self.bits >> 31;
        self.bits <<= 1;
        self.bitpos += 1;
        Ok(r != 0)
    }

    pub fn read_bit_no_refill(&mut self) -> bool {
        let r = self.bits >> 31;
        self.bits <<= 1;
        self.bitpos += 1;
        r != 0
    }

    /// Read |n| bits without refilling.
    pub fn read_bits_no_refill(&mut self, n: i32) -> i32 {
        let r = self.bits >> (32 - n);
        self.bits <<= n;
        self.bitpos += n;
        r as _
    }

    /// Read |n| bits without refilling, n may be zero.
    pub fn read_bits_no_refill_zero(&mut self, n: i32) -> i32 {
        let r = self.bits >> 1 >> (31 - n);
        self.bits <<= n;
        self.bitpos += n;
        r as _
    }

    pub fn read_more_than24bits(&mut self, source: &Core, n: i32) -> Res<i32> {
        let mut rv;
        if n <= 24 {
            rv = self.read_bits_no_refill_zero(n);
        } else {
            // no test coverage
            rv = self.read_bits_no_refill(24) << (n - 24);
            self.refill(source).at(self)?;
            rv += self.read_bits_no_refill(n - 24);
        }
        self.refill(source).at(self)?;
        Ok(rv)
    }

    pub fn read_more_than_24_bits_b(&mut self, source: &Core, n: i32) -> Res<i32> {
        let mut rv;
        if n <= 24 {
            rv = self.read_bits_no_refill_zero(n);
        } else {
            // no test coverage
            rv = self.read_bits_no_refill(24) << (n - 24);
            self.refill_backwards(source).at(self)?;
            rv += self.read_bits_no_refill(n - 24);
        }
        self.refill_backwards(source).at(self)?;
        Ok(rv)
    }

    /// Reads an offset code parametrized by |v|.
    pub fn read_distance(&mut self, source: &Core, v: i32) -> Res<i32> {
        let w;
        let m;
        let n;
        let rv;
        if v < 0xF0 {
            n = (v >> 4) + 4;
            w = (self.bits | 1).rotate_left(n as u32);
            self.bitpos += n;
            m = (2 << n) - 1;
            self.bits = w & !m;
            rv = ((w & m) << 4) + (v & 0xF) as u32 - 248;
        } else {
            n = v - 0xF0 + 4;
            w = (self.bits | 1).rotate_left(n as u32);
            self.bitpos += n;
            m = (2 << n) - 1;
            self.bits = w & !m;
            let base = 8322816 + u64::from((w & m) << 12);
            self.refill(source).at(self)?;
            rv = far_distance(base + u64::from(self.bits >> 20))?;
            self.bitpos += 12;
            self.bits <<= 12;
        }
        self.refill(source).at(self)?;
        Ok(rv as _)
    }

    /// Reads an offset code parametrized by |v|, backwards.
    pub fn read_distance_b(&mut self, source: &Core, v: i32) -> Res<i32> {
        let w;
        let m;
        let n;
        let rv;

        if v < 0xF0 {
            n = (v >> 4) + 4;
            w = (self.bits | 1).rotate_left(n as u32);
            self.bitpos += n;
            m = (2 << n) - 1;
            self.bits = w & !m;
            rv = ((w & m) << 4) + (v & 0xF) as u32 - 248;
        } else {
            n = v - 0xF0 + 4;
            w = (self.bits | 1).rotate_left(n as u32);
            self.bitpos += n;
            m = (2 << n) - 1;
            self.bits = w & !m;
            let base = 8322816 + u64::from((w & m) << 12);
            self.refill_backwards(source).at(self)?;
            rv = far_distance(base + u64::from(self.bits >> (32 - 12)))?;
            self.bitpos += 12;
            self.bits <<= 12;
        }
        self.refill_backwards(source).at(self)?;
        Ok(rv as _)
    }

    /// Reads a length code.
    pub fn read_length(&mut self, source: &Core) -> Res<i32> {
        let mut n;
        n = self.leading_zeros();
        ensure!(n <= 12);
        self.bitpos += n;
        self.bits <<= n;
        self.refill(source).at(self)?;
        n += 7;
        self.bitpos += n;
        let rv = (self.bits >> (32 - n)) - 64;
        self.bits <<= n;
        self.refill(source).at(self)?;
        Ok(rv as _)
    }

    /// Reads a length code, backwards.
    pub fn read_length_b(&mut self, source: &Core) -> Res<i32> {
        let mut n = self.leading_zeros();
        ensure!(n <= 12);
        self.bitpos += n;
        self.bits <<= n;
        self.refill_backwards(source).at(self)?;
        n += 7;
        self.bitpos += n;
        let rv = (self.bits >> (32 - n)) - 64;
        self.bits <<= n;
        self.refill_backwards(source).at(self)?;
        Ok(rv as _)
    }

    pub fn read_fluff(&mut self, num_symbols: i32) -> usize {
        if num_symbols == 256 {
            return 0;
        }

        let mut x = 257 - num_symbols;
        if x > num_symbols {
            x = num_symbols;
        }

        x *= 2;

        let y = (x - 1i32).ilog2() + 1;

        let v = self.bits >> (32 - y);
        let z = (1 << y) - x as u32;

        if (v >> 1) >= z {
            self.bits <<= y;
            self.bitpos += y as i32;
            (v - z) as _
        } else {
            self.bits <<= y - 1;
            self.bitpos += (y - 1) as i32;
            (v >> 1) as _
        }
    }

    pub fn leading_zeros(&self) -> i32 {
        self.bits.leading_zeros() as _
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::pointer::input;

    /// The two longest offset codes of a damaged stream pass what an offset holds (`i32`): an error, not a sum that overflows or a distance of the other sign.
    #[test]
    fn a_distance_past_an_offset_is_refused() {
        // all bits set: every code is at its largest
        let data = [0xFFu8; 16];
        let (mut output, mut scratch, mut tmp) = ([], [], []);
        let core = Core::new(&data, &mut output, &mut scratch, &mut tmp, 0, 0);
        let forward = |v| {
            let mut r = BitReader {
                bitpos: 24,
                bits: 0,
                p: input(0),
                p_end: input(data.len()),
            };
            r.refill(&core).unwrap();
            r.read_distance(&core, v).map_err(|_| ())
        };
        let backwards = |v| {
            let mut r = BitReader {
                bitpos: 24,
                bits: 0,
                p: input(data.len()),
                p_end: input(0),
            };
            r.refill_backwards(&core).unwrap();
            r.read_distance_b(&core, v).map_err(|_| ())
        };
        for v in [0xFE, 0xFF] {
            assert_eq!(forward(v), Err(()), "{v:#x}");
            assert_eq!(backwards(v), Err(()), "{v:#x} backwards");
        }
        // the longest that fit are read as before
        for (v, want) in [(0xEF, 8_388_359), (0xF0, 8_453_887), (0xFD, 1_082_064_639)] {
            assert_eq!(forward(v), Ok(want), "{v:#x}");
            assert_eq!(backwards(v), Ok(want), "{v:#x} backwards");
        }
    }
}
