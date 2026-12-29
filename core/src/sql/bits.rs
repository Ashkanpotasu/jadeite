//! Ciągi bitów `bit(n)` i `bit varying(n)` jak w PostgreSQL (8d: na nich pgvector liczy odległości Hamminga i Jaccarda).
//!
//! Bity leżą od najstarszego bitu pierwszego bajtu; nieużyte bity ostatniego bajtu są zerami.
//! W wierszu (format pliku 15): `[liczba bitów varint][bajty]`. Klucz indeksu: bajty z `00` → `00 FF`, `00 00`,
//! liczba bitów u32 BE – kolejność jak `bitcmp` (bajty, potem długość), klucz odtwarza wartość.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use super::codec::{Reader, put_varint};
use crate::error::{Error, Result, sql_err};

/// Najdłuższy ciąg bitów (jak w PostgreSQL: `VARBITMAXLEN`).
pub const MAX_BITS: usize = 83_886_080;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Inner {
    len: u32,
    bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BitString(Arc<Inner>);

fn bytes_for(len: usize) -> usize {
    len.div_ceil(8)
}

impl BitString {
    /// Z bajtów: nieużyte bity ostatniego bajtu są zerowane.
    pub(crate) fn from_bytes(len: usize, mut bytes: Vec<u8>) -> BitString {
        bytes.resize(bytes_for(len), 0);
        if !len.is_multiple_of(8)
            && let Some(last) = bytes.last_mut()
        {
            *last &= 0xFFu8 << (8 - len % 8);
        }
        BitString(Arc::new(Inner { len: len as u32, bytes }))
    }

    pub(crate) fn zeros(len: usize) -> BitString {
        BitString::from_bytes(len, Vec::new())
    }

    /// Parses a bit string literal (`101`, `B101`, or hex `X1F`).
    pub fn parse(text: &str) -> Result<BitString> {
        let (hex, digits) = match text.as_bytes().first() {
            Some(b'b' | b'B') => (false, &text[1..]),
            Some(b'x' | b'X') => (true, &text[1..]),
            _ => (false, text),
        };
        let len = if hex { digits.len() * 4 } else { digits.chars().count() };
        if len > MAX_BITS {
            return Err(sql_err("54000", format!("bit string length exceeds the maximum allowed ({MAX_BITS})")));
        }
        let mut out = BitString::zeros(len);
        let bytes = &mut Arc::make_mut(&mut out.0).bytes;
        for (i, c) in digits.chars().enumerate() {
            if hex {
                let Some(d) = c.to_digit(16) else {
                    return Err(sql_err("22P02", format!("\"{c}\" is not a valid hexadecimal digit")));
                };
                bytes[i / 2] |= (d as u8) << if i % 2 == 0 { 4 } else { 0 };
            } else {
                match c {
                    '0' => {}
                    '1' => bytes[i / 8] |= 0x80 >> (i % 8),
                    c => return Err(sql_err("22P02", format!("\"{c}\" is not a valid binary digit"))),
                }
            }
        }
        Ok(out)
    }

    pub fn len(&self) -> usize {
        self.0.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0.bytes
    }

    pub fn get(&self, i: usize) -> bool {
        self.0.bytes[i / 8] & (0x80 >> (i % 8)) != 0
    }

    /// Dopasowanie długości: dopełnienie zerami albo obcięcie z prawej (rzutowanie jawne).
    pub(crate) fn resized(&self, len: usize) -> BitString {
        BitString::from_bytes(len, self.0.bytes.clone())
    }

    pub fn count_ones(&self) -> u64 {
        self.0.bytes.iter().map(|b| u64::from(b.count_ones())).sum()
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, u64::from(self.0.len));
        out.extend(&self.0.bytes);
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<BitString> {
        let len = r.len().ok()?;
        if len > MAX_BITS {
            return None;
        }
        let bytes = r.bytes(bytes_for(len)).ok()?.to_vec();
        let b = BitString::from_bytes(len, bytes.clone());
        (b.0.bytes == bytes).then_some(b)
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for &b in &self.0.bytes {
            out.push(b);
            if b == 0 {
                out.push(0xFF);
            }
        }
        out.extend([0, 0]);
        out.extend(self.0.len.to_be_bytes());
    }

    /// Jak `bitcmp`: bajty na wspólnej długości, potem liczba bitów.
    pub(crate) fn compare(&self, other: &BitString) -> Ordering {
        let n = self.0.bytes.len().min(other.0.bytes.len());
        self.0.bytes[..n].cmp(&other.0.bytes[..n]).then(self.0.len.cmp(&other.0.len))
    }

    fn same_size(&self, other: &BitString, what: &str) -> Result<()> {
        if self.0.len != other.0.len {
            return Err(sql_err("22026", format!("cannot {what} bit strings of different sizes")));
        }
        Ok(())
    }

    fn zip(&self, other: &BitString, f: impl Fn(u8, u8) -> u8) -> BitString {
        let bytes = self.0.bytes.iter().zip(&other.0.bytes).map(|(a, b)| f(*a, *b)).collect();
        BitString::from_bytes(self.len(), bytes)
    }

    pub fn and(&self, other: &BitString) -> Result<BitString> {
        self.same_size(other, "AND")?;
        Ok(self.zip(other, |a, b| a & b))
    }

    pub fn or(&self, other: &BitString) -> Result<BitString> {
        self.same_size(other, "OR")?;
        Ok(self.zip(other, |a, b| a | b))
    }

    pub fn xor(&self, other: &BitString) -> Result<BitString> {
        self.same_size(other, "XOR")?;
        Ok(self.zip(other, |a, b| a ^ b))
    }

    pub fn not(&self) -> BitString {
        BitString::from_bytes(self.len(), self.0.bytes.iter().map(|b| !b).collect())
    }

    /// Shifts left by `n` bits (right if negative), keeping the original length and filling with zeros.
    pub fn shift_left(&self, n: i64) -> BitString {
        let len = self.len() as i64;
        let mut out = BitString::zeros(self.len());
        let bytes = &mut Arc::make_mut(&mut out.0).bytes;
        for i in 0..len {
            let from = i + n;
            if (0..len).contains(&from) && self.get(from as usize) {
                bytes[i as usize / 8] |= 0x80 >> (i % 8);
            }
        }
        out
    }

    pub fn concat(&self, other: &BitString) -> Result<BitString> {
        let len = self.len() + other.len();
        if len > MAX_BITS {
            return Err(sql_err("54000", format!("bit string length exceeds the maximum allowed ({MAX_BITS})")));
        }
        let mut out = self.resized(len);
        let bytes = &mut Arc::make_mut(&mut out.0).bytes;
        for i in 0..other.len() {
            if other.get(i) {
                let at = self.len() + i;
                bytes[at / 8] |= 0x80 >> (at % 8);
            }
        }
        Ok(out)
    }

    /// Wartość z liczby całkowitej: `bits` najmłodszych bitów (jak `int4::bit(n)`).
    pub(crate) fn from_int(v: i64, len: usize) -> BitString {
        let mut out = BitString::zeros(len);
        let bytes = &mut Arc::make_mut(&mut out.0).bytes;
        for i in 0..len {
            let shift = len - 1 - i;
            let bit = if shift >= 64 { v < 0 } else { (v >> shift) & 1 == 1 };
            if bit {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }
        out
    }

    /// Liczba z ostatnich `max` bitów; dłuższy ciąg z jedynką poza zakresem → `integer out of range`.
    pub(crate) fn to_int(&self, max: usize, name: &str) -> Result<i64> {
        let len = self.len();
        if len > max && (0..len - max).any(|i| self.get(i)) {
            return Err(sql_err("22003", format!("{name} out of range")));
        }
        let mut v: u64 = 0;
        for i in len.saturating_sub(max)..len {
            v = (v << 1) | u64::from(self.get(i));
        }
        Ok(match max {
            32 => i64::from(v as u32 as i32),
            _ => v as i64,
        })
    }
}

impl fmt::Display for BitString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s: String = (0..self.len()).map(|i| if self.get(i) { '1' } else { '0' }).collect();
        f.write_str(&s)
    }
}

impl fmt::Debug for BitString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::str::FromStr for BitString {
    type Err = Error;
    fn from_str(s: &str) -> Result<BitString> {
        BitString::parse(s)
    }
}

/// Różne długości w odległościach pgvector.
fn same_length(a: &BitString, b: &BitString) -> Result<()> {
    if a.len() != b.len() {
        return Err(sql_err("22000", format!("different bit lengths {} and {}", a.len(), b.len())));
    }
    Ok(())
}

/// Odległość Hamminga (pgvector `<~>`): liczba różnych bitów.
pub fn hamming(a: &BitString, b: &BitString) -> Result<f64> {
    same_length(a, b)?;
    Ok(a.0.bytes.iter().zip(&b.0.bytes).map(|(x, y)| f64::from((x ^ y).count_ones())).sum())
}

/// Odległość Jaccarda (pgvector `<%>`): `1 - |a∧b| / |a∨b|`; bez wspólnych jedynek = 1 (także dwa zera).
pub fn jaccard(a: &BitString, b: &BitString) -> Result<f64> {
    same_length(a, b)?;
    let (mut ab, mut aa, mut bb) = (0u64, 0u64, 0u64);
    for (x, y) in a.0.bytes.iter().zip(&b.0.bytes) {
        ab += u64::from((x & y).count_ones());
        aa += u64::from(x.count_ones());
        bb += u64::from(y.count_ones());
    }
    Ok(if ab == 0 { 1.0 } else { 1.0 - ab as f64 / (aa + bb - ab) as f64 })
}

pub fn invalid_length(len: usize, n: u32) -> Error {
    sql_err("22026", format!("bit string length {len} does not match type bit({n})"))
}

pub fn too_long(n: u32) -> Error {
    sql_err("22001", format!("bit string too long for type bit varying({n})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> BitString {
        BitString::parse(s).unwrap()
    }

    #[test]
    fn text_ops_and_order() {
        assert_eq!(b("10110").to_string(), "10110");
        assert_eq!(b("X1F").to_string(), "00011111");
        assert_eq!(b("B101").to_string(), "101");
        assert!(BitString::parse("102").is_err());
        assert_eq!(b("1100").and(&b("1010")).unwrap().to_string(), "1000");
        assert_eq!(b("1100").xor(&b("1010")).unwrap().to_string(), "0110");
        assert!(b("1").and(&b("10")).is_err());
        assert_eq!(b("10011").shift_left(2).to_string(), "01100");
        assert_eq!(b("10011").shift_left(-2).to_string(), "00100");
        assert_eq!(b("101").concat(&b("11")).unwrap().to_string(), "10111");
        assert_eq!(b("101").not().to_string(), "010");
        assert_eq!(BitString::from_int(5, 4).to_string(), "0101");
        assert_eq!(BitString::from_int(-1, 3).to_string(), "111");
        assert_eq!(b("101").to_int(32, "integer").unwrap(), 5);
        assert_eq!(b("11111111111111111111111111111111").to_int(32, "integer").unwrap(), -1);
        assert_eq!(hamming(&b("1010"), &b("0110")).unwrap(), 2.0);
        assert_eq!(jaccard(&b("0000"), &b("0000")).unwrap(), 1.0);
        assert_eq!(jaccard(&b("1100"), &b("1010")).unwrap(), 1.0 - 1.0 / 3.0);
        let list = ["", "0", "00", "1", "10", "1000000001", "11", "X00", "X0000", "X80"];
        for x in list {
            for y in list {
                let (bx, by) = (b(x), b(y));
                let (mut kx, mut ky) = (Vec::new(), Vec::new());
                bx.push_key(&mut kx);
                by.push_key(&mut ky);
                assert_eq!(kx.cmp(&ky), bx.compare(&by), "{x} {y}");
            }
        }
    }
}
