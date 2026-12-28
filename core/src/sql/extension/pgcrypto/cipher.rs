//! Szyfry blokowe i ich tryby (ECB, CBC, CFB) dla `encrypt()` i `decrypt()`.
//!
//! Same szyfry są z crate-ów RustCrypto; tryb to kilka linii, które łączą bloki.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, BlockSizeUser, KeyInit};
use zeroize::Zeroizing;

use super::{Failure, bad_name};
use crate::error::Result;
use crate::interrupt;

/// Największy blok w bajtach.
pub const MAX_BLOCK: usize = 16;

/// Co tyle bloków sprawdzamy, czy ktoś nie przerwał instrukcji.
const CHECK: usize = 1 << 14;

/// Szyfr z ustawionym kluczem. `encrypt` i `decrypt` zmieniają jeden blok w miejscu.
pub trait Block {
    fn size(&self) -> usize;
    fn encrypt(&self, block: &mut [u8]);
    fn decrypt(&self, block: &mut [u8]);
}

impl<C: BlockCipherEncrypt + BlockCipherDecrypt + BlockSizeUser> Block for C {
    fn size(&self) -> usize {
        C::block_size()
    }

    fn encrypt(&self, block: &mut [u8]) {
        let (blocks, _) = Array::slice_as_chunks_mut(block);
        self.encrypt_blocks(blocks);
    }

    fn decrypt(&self, block: &mut [u8]) {
        let (blocks, _) = Array::slice_as_chunks_mut(block);
        self.decrypt_blocks(blocks);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Blowfish,
    Des,
    TripleDes,
    Cast5,
    Aes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ecb,
    Cbc,
    Cfb,
}

/// Szyfr z kluczem dowolnej długości: za długi jest obcinany, a za krótki dopełniany zerami tam, gdzie robi to PostgreSQL.
pub fn with_key(kind: Kind, key: &[u8]) -> std::result::Result<Box<dyn Block>, Failure> {
    fn boxed<C: KeyInit + Block + 'static>(key: &[u8]) -> std::result::Result<Box<dyn Block>, Failure> {
        C::new_from_slice(key).map(|c| Box::new(c) as Box<dyn Block>).map_err(|_| Failure::CipherInit)
    }
    let cut = |max: usize| &key[..key.len().min(max)];
    let padded = |n: usize| {
        let mut k = Zeroizing::new(cut(n).to_vec());
        k.resize(n, 0);
        k
    };
    match kind {
        Kind::Blowfish | Kind::Cast5 if key.is_empty() => Err(Failure::CipherInit),
        // klucz jest powtarzany w kółko, więc cztery kopie krótkiego znaczą to samo, a crate nie przyjmuje krótszych niż 4 bajty
        Kind::Blowfish if key.len() < 4 => boxed::<blowfish::Blowfish>(&Zeroizing::new(key.repeat(4))),
        Kind::Blowfish => boxed::<blowfish::Blowfish>(cut(56)),
        Kind::Des => boxed::<des::Des>(&padded(8)),
        Kind::TripleDes => boxed::<des::TdesEde3>(&padded(24)),
        // krótszy klucz i tak jest dopełniany zerami (RFC 2144)
        Kind::Cast5 if key.len() < 5 => boxed::<cast5::Cast5>(&padded(5)),
        Kind::Cast5 => boxed::<cast5::Cast5>(cut(16)),
        Kind::Aes => match key.len() {
            0..=16 => boxed::<aes::Aes128>(&padded(16)),
            17..=24 => boxed::<aes::Aes192>(&padded(24)),
            _ => boxed::<aes::Aes256>(&padded(32)),
        },
    }
}

/// Szyfr, tryb i dopełnianie z nazwy, np. `aes-cbc/pad:pkcs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    kind: Kind,
    mode: Mode,
    padding: bool,
}

impl Spec {
    pub fn parse(name: &str) -> Result<Spec> {
        let name = super::plain_name(name);
        Spec::read(&name).map_err(|f| bad_name(&name, f))
    }

    fn read(name: &str) -> std::result::Result<Spec, Failure> {
        let mut parts = name.split('/');
        let cipher = parts.next().unwrap_or_default();
        let mut pad = "pkcs";
        for option in parts.filter(|p| !p.is_empty()) {
            match option.split_once(':') {
                Some(("pad", value)) => pad = value,
                Some(_) => return Err(Failure::BadOption),
                None => return Err(Failure::BadFormat),
            }
        }
        let (kind, mode) = match cipher {
            "bf" | "blowfish" | "bf-cbc" | "blowfish-cbc" => (Kind::Blowfish, Mode::Cbc),
            "bf-ecb" | "blowfish-ecb" => (Kind::Blowfish, Mode::Ecb),
            "bf-cfb" | "blowfish-cfb" => (Kind::Blowfish, Mode::Cfb),
            "des" | "des-cbc" => (Kind::Des, Mode::Cbc),
            "des-ecb" => (Kind::Des, Mode::Ecb),
            "3des" | "3des-cbc" | "des3-cbc" => (Kind::TripleDes, Mode::Cbc),
            "3des-ecb" | "des3-ecb" => (Kind::TripleDes, Mode::Ecb),
            "cast5" | "cast5-cbc" => (Kind::Cast5, Mode::Cbc),
            "cast5-ecb" => (Kind::Cast5, Mode::Ecb),
            "aes" | "aes-cbc" | "rijndael" | "rijndael-cbc" => (Kind::Aes, Mode::Cbc),
            "aes-ecb" | "rijndael-ecb" => (Kind::Aes, Mode::Ecb),
            "aes-cfb" | "rijndael-cfb" => (Kind::Aes, Mode::Cfb),
            _ => return Err(Failure::NoCipher),
        };
        let padding = match pad {
            "pkcs" => mode != Mode::Cfb, // CFB działa na dowolnej liczbie bajtów
            "none" => false,
            _ => return Err(Failure::NoCipher),
        };
        Ok(Spec { kind, mode, padding })
    }

    /// Klucz i wektor początkowy (za krótki jest dopełniany zerami).
    fn start(self, key: &[u8], iv: &[u8]) -> std::result::Result<(Box<dyn Block>, [u8; MAX_BLOCK]), Failure> {
        let cipher = with_key(self.kind, key)?;
        let mut last = [0; MAX_BLOCK];
        let n = iv.len().min(cipher.size());
        last[..n].copy_from_slice(&iv[..n]);
        Ok((cipher, last))
    }

    pub fn encrypt(self, data: &[u8], key: &[u8], iv: &[u8]) -> Result<std::result::Result<Vec<u8>, Failure>> {
        let (cipher, mut last) = match self.start(key, iv) {
            Ok(x) => x,
            Err(f) => return Ok(Err(f)),
        };
        let size = cipher.size();
        let mut out = Vec::with_capacity(data.len() + size);
        out.extend_from_slice(data);
        if self.padding {
            let n = size - data.len() % size;
            out.resize(data.len() + n, n as u8);
        } else if self.mode != Mode::Cfb && !data.len().is_multiple_of(size) {
            return Ok(Err(Failure::Encrypt));
        }
        for (i, block) in out.chunks_mut(size).enumerate() {
            if i % CHECK == 0 {
                interrupt::check()?;
            }
            match self.mode {
                Mode::Ecb => cipher.encrypt(block),
                Mode::Cbc => {
                    xor(block, &last);
                    cipher.encrypt(block);
                    last[..size].copy_from_slice(block);
                }
                Mode::Cfb => {
                    cipher.encrypt(&mut last[..size]);
                    xor(block, &last);
                    last[..block.len()].copy_from_slice(block);
                }
            }
        }
        Ok(Ok(out))
    }

    pub fn decrypt(self, data: &[u8], key: &[u8], iv: &[u8]) -> Result<std::result::Result<Vec<u8>, Failure>> {
        let (cipher, mut last) = match self.start(key, iv) {
            Ok(x) => x,
            Err(f) => return Ok(Err(f)),
        };
        let size = cipher.size();
        if self.mode != Mode::Cfb && !data.len().is_multiple_of(size) {
            return Ok(Err(Failure::Decrypt));
        }
        let mut out = data.to_vec();
        for (i, block) in out.chunks_mut(size).enumerate() {
            if i % CHECK == 0 {
                interrupt::check()?;
            }
            let mut before = [0; MAX_BLOCK];
            before[..block.len()].copy_from_slice(block);
            match self.mode {
                Mode::Ecb => cipher.decrypt(block),
                Mode::Cbc => {
                    cipher.decrypt(block);
                    xor(block, &last);
                    last = before;
                }
                Mode::Cfb => {
                    cipher.encrypt(&mut last[..size]);
                    xor(block, &last);
                    last = before;
                }
            }
        }
        if self.padding {
            let n = out.last().map_or(0, |n| usize::from(*n));
            if n == 0 || n > size || !out.ends_with(&[n as u8; MAX_BLOCK][..n]) {
                return Ok(Err(Failure::Decrypt));
            }
            out.truncate(out.len() - n);
        }
        Ok(Ok(out))
    }
}

fn xor(block: &mut [u8], with: &[u8]) {
    block.iter_mut().zip(with).for_each(|(b, w)| *b ^= w);
}
