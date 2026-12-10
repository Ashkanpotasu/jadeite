//! Wspólny układ każdej strony:
//!
//! ```text
//! offset  rozmiar  pole
//! 0       4        suma kontrolna CRC32C (liczona z id strony + bajtów 4..PAGE_SIZE)
//! 4       1        typ strony
//! 5..     ...      zależnie od typu
//! ```
//!
//! Suma kontrolna jest „zasiana” numerem strony, więc wykrywa nie tylko
//! przekłamane bajty, ale też strony zapisane pod złym adresem (misdirected writes).

pub const PAGE_SIZE: usize = 4096;
pub type PageId = u64;
pub type PageBuf = [u8; PAGE_SIZE];

pub const OFF_TYPE: usize = 4;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageType {
    Header = 1,
    Leaf = 2,
    Internal = 3,
    FreeList = 4,
    Overflow = 5,
    /// Blok klucza zaszyfrowanej bazy (patrz `crypto`).
    Key = 6,
    /// Strona główna indeksu HNSW (format 16, `sql/hnsw.rs`).
    HnswMeta = 7,
    /// Strona węzłów grafu HNSW.
    HnswNodes = 8,
}

pub fn checksum(buf: &PageBuf, id: PageId) -> u32 {
    let seed = crc32c::crc32c(&id.to_le_bytes());
    crc32c::crc32c_append(seed, &buf[4..])
}

/// Wpisuje sumę kontrolną przed zapisem na dysk.
pub fn seal(buf: &mut PageBuf, id: PageId) {
    let c = checksum(buf, id);
    buf[0..4].copy_from_slice(&c.to_le_bytes());
}

/// Sprawdza sumę kontrolną po odczycie z dysku.
pub fn verify(buf: &PageBuf, id: PageId) -> bool {
    get_u32(buf, 0) == checksum(buf, id)
}

#[inline]
pub fn get_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}
#[inline]
pub fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
#[inline]
pub fn get_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}
#[inline]
pub fn put_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
#[inline]
pub fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
#[inline]
pub fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// Szybki hasz dla numerów stron (mnożenie Fibonacciego zamiast SipHash).
#[derive(Default)]
pub struct PageIdHasher(u64);

impl std::hash::Hasher for PageIdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Mapa o kluczu = numer strony.
pub type PageMap<V> = std::collections::HashMap<PageId, V, std::hash::BuildHasherDefault<PageIdHasher>>;
