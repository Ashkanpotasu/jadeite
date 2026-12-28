//! Skróty według nazwy: to, co `digest()` i `hmac()` w PostgreSQL biorą z OpenSSL.

use sha1::Digest;

use super::super::super::md5::Md5;
use super::{Failure, bad_name};
use crate::error::Result;
use crate::interrupt;

/// Skrót liczony porcjami. `finish` zeruje stan, więc tym samym obiektem można policzyć następny.
pub trait Hasher {
    fn update(&mut self, data: &[u8]);
    fn finish(&mut self) -> Vec<u8>;
}

/// Skróty z crate-ów RustCrypto.
struct Crate<D>(D);

impl<D: Digest + Default> Hasher for Crate<D> {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).finalize().to_vec()
    }
}

impl Hasher for Md5 {
    fn update(&mut self, data: &[u8]) {
        Md5::update(self, data);
    }

    fn finish(&mut self) -> Vec<u8> {
        Md5::finish(self).to_vec()
    }
}

fn create<D: Digest + Default + 'static>() -> Box<dyn Hasher> {
    Box::new(Crate(D::default()))
}

/// Algorytm: nazwa, rozmiar bloku (dla HMAC) i sposób utworzenia.
pub struct Algorithm {
    name: &'static str,
    block: usize,
    pub start: fn() -> Box<dyn Hasher>,
}

const fn algorithm(name: &'static str, block: usize, start: fn() -> Box<dyn Hasher>) -> Algorithm {
    Algorithm { name, block, start }
}

static ALGORITHMS: [Algorithm; 17] = [
    algorithm("md5", 64, || Box::new(Md5::default())),
    algorithm("sha1", 64, create::<sha1::Sha1>),
    algorithm("sha224", 64, create::<sha2::Sha224>),
    algorithm("sha256", 64, create::<sha2::Sha256>),
    algorithm("sha384", 128, create::<sha2::Sha384>),
    algorithm("sha512", 128, create::<sha2::Sha512>),
    algorithm("sha512-224", 128, create::<sha2::Sha512_224>),
    algorithm("sha512-256", 128, create::<sha2::Sha512_256>),
    algorithm("sha3-224", 144, create::<sha3::Sha3_224>),
    algorithm("sha3-256", 136, create::<sha3::Sha3_256>),
    algorithm("sha3-384", 104, create::<sha3::Sha3_384>),
    algorithm("sha3-512", 72, create::<sha3::Sha3_512>),
    algorithm("ripemd160", 64, create::<ripemd::Ripemd160>),
    algorithm("ripemd", 64, create::<ripemd::Ripemd160>),
    algorithm("rmd160", 64, create::<ripemd::Ripemd160>),
    algorithm("blake2b512", 128, create::<blake2::Blake2b512>),
    algorithm("blake2s256", 64, create::<blake2::Blake2s256>),
];

pub fn find(name: &str) -> Option<&'static Algorithm> {
    ALGORITHMS.iter().find(|a| a.name == name)
}

/// Algorytm o nazwie podanej przez użytkownika.
pub fn named(name: &str) -> Result<&'static Algorithm> {
    let name = super::plain_name(name);
    find(&name).ok_or_else(|| bad_name(&name, Failure::NoHash))
}

/// Dokłada dane porcjami, żeby długie liczenie dało się przerwać.
pub fn feed(h: &mut dyn Hasher, data: &[u8]) -> Result<()> {
    for part in data.chunks(1 << 20) {
        interrupt::check()?;
        h.update(part);
    }
    Ok(())
}

pub fn digest(a: &Algorithm, data: &[u8]) -> Result<Vec<u8>> {
    let mut h = (a.start)();
    feed(&mut *h, data)?;
    Ok(h.finish())
}

/// HMAC (RFC 2104).
pub fn hmac(a: &Algorithm, key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut block = if key.len() > a.block { digest(a, key)? } else { key.to_vec() };
    block.resize(a.block, 0);
    let pad = |x: u8| block.iter().map(|b| b ^ x).collect::<Vec<u8>>();
    let mut h = (a.start)();
    h.update(&pad(0x36));
    feed(&mut *h, data)?;
    let inner = h.finish();
    h.update(&pad(0x5C));
    h.update(&inner);
    Ok(h.finish())
}
