//! Skrót MD5 (RFC 1321) dla funkcji `md5()`. Tylko dla zgodności z PostgreSQL: do haseł i podpisów się nie nadaje.

/// Przesunięcia w czterech rundach.
const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];

/// Stałe `floor(2^32 · |sin(i + 1)|)`.
const K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1,
    0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453,
    0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942,
    0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
    0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d,
    0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn block(state: &mut [u32; 4], chunk: &[u8; 64]) {
    let words: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]));
    let [mut a, mut b, mut c, mut d] = *state;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), 5 * i + 1),
            2 => (b ^ c ^ d, 3 * i + 5),
            _ => (c ^ (b | !d), 7 * i),
        };
        let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(words[g % 16]);
        (a, d, c, b) = (d, c, b, b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4])));
    }
    for (s, x) in state.iter_mut().zip([a, b, c, d]) {
        *s = s.wrapping_add(x);
    }
}

/// Skrót zapisany szesnastkowo małymi literami.
pub fn hex(data: &[u8]) -> String {
    digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn digest(data: &[u8]) -> [u8; 16] {
    let mut m = Md5::default();
    m.update(data);
    m.finish()
}

/// MD5 liczone porcjami.
pub struct Md5 {
    state: [u32; 4],
    /// Bajty, które nie wypełniły jeszcze bloku: pierwsze `len % 64`.
    rest: [u8; 64],
    len: u64,
}

impl Default for Md5 {
    fn default() -> Md5 {
        Md5 { state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476], rest: [0; 64], len: 0 }
    }
}

impl Md5 {
    pub fn update(&mut self, mut data: &[u8]) {
        let used = (self.len % 64) as usize;
        self.len = self.len.wrapping_add(data.len() as u64);
        if used > 0 {
            let n = data.len().min(64 - used);
            self.rest[used..used + n].copy_from_slice(&data[..n]);
            if used + n < 64 {
                return;
            }
            block(&mut self.state, &self.rest);
            data = &data[n..];
        }
        let (blocks, rest) = data.as_chunks::<64>();
        blocks.iter().for_each(|b| block(&mut self.state, b));
        self.rest[..rest.len()].copy_from_slice(rest);
    }

    /// Wynik; dalej można liczyć następny skrót od początku.
    pub fn finish(&mut self) -> [u8; 16] {
        // dopełnienie: bajt 0x80, zera i długość w bitach
        let (bits, used) = (self.len.wrapping_mul(8), (self.len % 64) as usize);
        let zeros = if used < 56 { 56 - used } else { 120 - used };
        let mut tail = [0; 72];
        tail[0] = 0x80;
        tail[zeros..zeros + 8].copy_from_slice(&bits.to_le_bytes());
        self.update(&tail[..zeros + 8]);
        let state = std::mem::take(self).state;
        std::array::from_fn(|i| state[i / 4].to_le_bytes()[i % 4])
    }
}

#[cfg(test)]
mod tests {
    use super::hex;

    /// Przykłady z RFC 1321 (dodatek A.5) i długości przy granicy bloku.
    #[test]
    fn rfc_examples() {
        for (text, want) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            ("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789", "d174ab98d277d9f5a5611c2c9f419d9f"),
            ("12345678901234567890123456789012345678901234567890123456789012345678901234567890", "57edf4a22be3c955ac49da2e2107b67a"),
        ] {
            assert_eq!(hex(text.as_bytes()), want, "{text}");
        }
        MD5_OF_X.iter().for_each(|(n, want)| assert_eq!(hex("x".repeat(*n).as_bytes()), *want, "{n}"));
    }

    const MD5_OF_X: [(usize, &str); 5] = [
        (55, "04364420e25c512fd958a70738aa8f72"),
        (56, "668a72d5ba17f08e62dabcafad6db14b"),
        (63, "7dc2ca208106a2f703567bdff99d8981"),
        (64, "c1bb4f81d892b2d57947682aeb252456"),
        (119, "ab347a5f68c8a443cfcddc633f12c24f"),
    ];
}
