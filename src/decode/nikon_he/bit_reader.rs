//! MSB-first big-endian bitstream reader for Nikon HE / HE* (JPEG XS / TicoRAW).
//!
//! Ported from LibRaw PR #826 (`nikon_he_bit_reader.{h,cpp}`, LGPL-2.1 / CDDL-1.0)
//! into pure safe Rust with zero `unsafe`.

/// MSB-first big-endian bitstream reader.
///
/// Pending bits are left-justified (MSB-aligned) within a 64-bit register.
/// The next bit to be consumed is at bit 63.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    cursor: usize,
    underflow: bool,
    register: u64,
    bits_available: u32,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            cursor: 0,
            underflow: false,
            register: 0,
            bits_available: 0,
        }
    }

    #[inline]
    pub(crate) fn underflow(&self) -> bool {
        self.underflow
    }

    #[inline]
    fn refill(&mut self) {
        let remaining = self.data.len().saturating_sub(self.cursor);
        if remaining == 0 {
            return;
        }
        let (word, added_bits) = if remaining >= 4 {
            let b0 = u32::from(self.data[self.cursor]);
            let b1 = u32::from(self.data[self.cursor + 1]);
            let b2 = u32::from(self.data[self.cursor + 2]);
            let b3 = u32::from(self.data[self.cursor + 3]);
            self.cursor += 4;
            ((b0 << 24) | (b1 << 16) | (b2 << 8) | b3, 32u32)
        } else {
            let mut w = 0u32;
            for i in 0..remaining {
                w = (w << 8) | u32::from(self.data[self.cursor + i]);
            }
            w <<= (4 - remaining) * 8;
            self.cursor = self.data.len();
            (w, (remaining as u32) * 8)
        };

        let shift = 32u32.saturating_sub(self.bits_available);
        self.register |= u64::from(word) << shift;
        self.bits_available += added_bits;
    }

    /// Reads `count` bits MSB-first (`count` in `1..=32`).
    #[inline]
    pub(crate) fn read_bits(&mut self, count: u32) -> u32 {
        debug_assert!((1..=32).contains(&count));
        while self.bits_available < count {
            if self.cursor >= self.data.len() {
                self.underflow = true;
                let result = (self.register >> (64 - count)) as u32;
                self.register = 0;
                self.bits_available = 0;
                return result;
            }
            self.refill();
        }
        let result = (self.register >> (64 - count)) as u32;
        self.register = self.register.wrapping_shl(count);
        self.bits_available -= count;
        result
    }

    /// Reads a plain unary code: counts leading 1-bits, then consumes the terminating 0-bit.
    #[inline]
    pub(crate) fn read_unary(&mut self) -> u32 {
        let mut count = 0u32;
        loop {
            if self.bits_available == 0 {
                if self.cursor >= self.data.len() {
                    self.underflow = true;
                    return count;
                }
                self.refill();
            }
            let is_one = (self.register >> 63) & 1;
            self.register <<= 1;
            self.bits_available -= 1;
            if is_one == 0 {
                return count;
            }
            count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bits_and_unary_and_detects_underflow() {
        let data = [0b1101_0111u8, 0b1000_0000u8];
        let mut br = BitReader::new(&data);
        assert_eq!(br.read_unary(), 2); // 110
        assert_eq!(br.read_bits(1), 1); // 1
        assert_eq!(br.read_bits(4), 0b0111); // 0111
        assert_eq!(br.read_unary(), 1); // 10
        assert!(!br.underflow());
        assert_eq!(br.read_bits(6), 0);
        assert!(!br.underflow());
        let _ = br.read_bits(1);
        assert!(br.underflow());
    }
}
