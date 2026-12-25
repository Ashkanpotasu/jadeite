//! Szyfrowanie pliku bazy i WAL.
//!
//! Dane szyfruje losowy **klucz danych**, a nie hasło. Klucz danych leży w pliku, w „bloku
//! klucza”, zaszyfrowany kluczem policzonym z hasła (Argon2id – celowo wolny i pamięciożerny,
//! żeby zgadywanie haseł było drogie). Zmiana hasła szyfruje więc na nowo tylko ten blok.
//!
//! Strona na dysku (4136 B): `[nonce 24][zaszyfrowane 4096][podpis 16]`. Podpis (tag GCM)
//! obejmuje też numer strony, więc wykrywa i zmianę bajtów, i podmianę stron miejscami.
//! Nie wykrywa podłożenia starszej wersji **tej samej** strony.
//!
//! Algorytm to [XAES-256-GCM](https://c2sp.org/XAES-256-GCM): zwykły AES-256-GCM, w którym
//! z klucza i pierwszych 12 bajtów nonce powstaje osobny klucz dla każdej strony. Sam GCM z losowym
//! nonce (12 B) byłby bezpieczny tylko przez ok. 4 mld zapisów jednym kluczem.
//!
//! Blok klucza (4096 B; dwie kopie na początku pliku, strony zaczynają się od bajtu 8192):
//! ```text
//! 0 CRC32C | 4 typ = Key | 8 magic "JADEITE\0" | 16 wersja formatu u32 | 20 rozmiar strony u32
//! 24 szyfr u32 (1 = XAES-256-GCM) | 28 funkcja hasła u32 (1 = Argon2id)
//! 32 pamięć KiB u32 | 36 przebiegi u32 | 40 wątki u32 | 48 sól 16 B
//! 64 nonce 24 B | 88 zaszyfrowany klucz danych 32 B | 120 podpis 16 B (obejmuje też bajty 4..64)
//! ```

use aes_gcm::aead::consts::U12;
use aes_gcm::aead::{AeadInOut, KeyInit, inout::InOutBuf};
use aes_gcm::aes::Aes256;
use aes_gcm::aes::cipher::BlockCipherEncrypt;
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::page::*;
use crate::pager::MAGIC;
/// Wersja układu bloku klucza (wprowadzonego w formacie 7). Zmienia się tylko razem z samym
/// blokiem, nie z każdą wersją formatu pliku.
const KEY_BLOCK_VERSION: u32 = 7;
use crate::storage::Storage;

const NONCE: usize = 24;
const TAG: usize = 16;
/// Rozmiar zaszyfrowanej strony na dysku.
pub const SEALED_PAGE: usize = NONCE + PAGE_SIZE + TAG;
/// „Numer strony” bloku klucza w WAL.
pub const KEY_PAGE: PageId = u64::MAX;
/// Koszt Argon2id dla nowych haseł: pamięć (KiB), przebiegi, wątki (64 MiB × 3, zalecenie
/// RFC 9106). Testy awarii otwierają bazę tysiące razy, więc mają koszt minimalny.
const COST: [u32; 3] = if cfg!(test) { [8, 1, 1] } else { [64 * 1024, 3, 1] };

/// Hasło do bazy. Nie pokazuje się w `Debug`, a po użyciu jest wymazywane z pamięci.
#[derive(Clone)]
pub struct Password(Zeroizing<String>);

impl<T: Into<String>> From<T> for Password {
    fn from(s: T) -> Password {
        Password(Zeroizing::new(s.into()))
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(***)")
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    Ok(b)
}

/// XAES-256-GCM.
struct Xaes {
    aes: Aes256,
    k1: Zeroizing<[u8; 16]>,
}

impl Xaes {
    fn new(key: &[u8; 32]) -> Xaes {
        let aes = Aes256::new(key.into());
        let mut l = [0u8; 16];
        aes.encrypt_block((&mut l).into());
        // podwojenie w GF(2^128), jak w CMAC
        let n = u128::from_be_bytes(l);
        let k1 = (n << 1) ^ if n >> 127 == 1 { 0x87 } else { 0 };
        Xaes { aes, k1: Zeroizing::new(k1.to_be_bytes()) }
    }

    /// AES-GCM z kluczem dla tego nonce.
    fn derive(&self, nonce: &[u8; NONCE]) -> Aes256Gcm {
        let mut key = Zeroizing::new([0u8; 32]);
        for (half, n) in key.as_chunks_mut::<16>().0.iter_mut().zip(1u8..) {
            half[..4].copy_from_slice(&[0, n, b'X', 0]);
            half[4..].copy_from_slice(&nonce[..12]);
            half.iter_mut().zip(self.k1.iter()).for_each(|(b, k)| *b ^= k);
            self.aes.encrypt_block(half.into());
        }
        Aes256Gcm::new((&*key).into())
    }

    /// Szyfruje `data` w miejscu i zwraca podpis.
    fn seal(&self, nonce: &[u8; NONCE], aad: &[u8], data: &mut [u8]) -> Result<[u8; TAG]> {
        let short: &Nonce<U12> = nonce[12..].try_into().expect("12 bytes");
        let tag = self.derive(nonce).encrypt_inout_detached(short, aad, InOutBuf::from(data));
        tag.map(Into::into).map_err(|_| Error::Io(std::io::Error::other("encryption failed")))
    }

    /// Odszyfrowuje w miejscu; `false` = zły klucz albo zmienione dane.
    fn open(&self, nonce: &[u8; NONCE], aad: &[u8], data: &mut [u8], tag: &[u8; TAG]) -> bool {
        let short: &Nonce<U12> = nonce[12..].try_into().expect("12 bytes");
        let tag: &Tag = tag.into();
        self.derive(nonce).decrypt_inout_detached(short, aad, InOutBuf::from(data), tag).is_ok()
    }
}

/// Szyfr z klucza policzonego z hasła i parametrów zapisanych w bloku klucza.
fn password_cipher(password: &Password, block: &PageBuf) -> Result<Xaes> {
    let key = stretch(password.0.as_bytes(), &block[48..64], [32, 36, 40].map(|off| get_u32(block, off)))?;
    Ok(Xaes::new(&key))
}

/// Argon2id: 32 bajty z hasła i soli. `cost` jak w [`COST`].
fn stretch(password: &[u8], salt: &[u8], [m, t, p]: [u32; 3]) -> Result<Zeroizing<[u8; 32]>> {
    // granice, żeby uszkodzony plik nie wymusił gigantycznej alokacji lub godzin liczenia
    let params = match (m, t, p) {
        (..=0x10_0000, ..=100, ..=64) => argon2::Params::new(m, t, p, Some(32)).ok(),
        _ => None,
    };
    let params = params.ok_or_else(|| Error::Corruption("invalid password parameters".into()))?;
    let mut out = Zeroizing::new([0u8; 32]);
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(password, salt, &mut *out)
        .map_err(|e| Error::Io(std::io::Error::other(format!("password hashing failed: {e}"))))?;
    Ok(out)
}

/// Skrót hasła roli: z niego hasła nie da się odczytać, można tylko sprawdzić, czy podane jest dobre.
#[derive(Clone, PartialEq)]
pub struct PasswordHash {
    cost: [u32; 3],
    salt: [u8; 16],
    hash: [u8; 32],
}

impl std::fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordHash(***)")
    }
}

impl PasswordHash {
    /// Rozmiar zapisu w katalogu.
    pub const SIZE: usize = 60;

    pub fn new(password: &str) -> Result<PasswordHash> {
        let salt = random()?;
        Ok(PasswordHash { cost: COST, salt, hash: *stretch(password.as_bytes(), &salt, COST)? })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let cost = self.cost.iter().flat_map(|n| n.to_le_bytes());
        cost.chain(self.salt).chain(self.hash).collect()
    }

    pub fn from_bytes(b: &[u8; PasswordHash::SIZE]) -> Option<PasswordHash> {
        let cost = [0, 4, 8].map(|i| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]));
        Some(PasswordHash { cost, salt: b[12..28].try_into().ok()?, hash: b[28..].try_into().ok()? })
    }
}

/// Klucz danych otwartej bazy.
pub struct Cipher {
    key: Zeroizing<[u8; 32]>,
    xaes: Xaes,
}

impl Cipher {
    fn new(key: Zeroizing<[u8; 32]>) -> Cipher {
        Cipher { xaes: Xaes::new(&key), key }
    }

    /// Nowy, losowy klucz danych (nowa baza).
    pub fn generate() -> Result<Cipher> {
        Ok(Cipher::new(Zeroizing::new(random()?)))
    }

    /// Osobno, żeby duży bufor na stosie nie obciążał odczytu niezaszyfrowanych stron.
    #[inline(never)]
    fn read(&self, file: &dyn Storage, off: u64, id: PageId, buf: &mut PageBuf) -> Result<()> {
        let mut raw = [0u8; SEALED_PAGE];
        file.read_at(&mut raw, off)?;
        self.open_raw(&raw, id, buf)
    }

    /// Odszyfrowuje stronę w postaci dyskowej (`raw`, 4136 B) i sprawdza jej podpis.
    fn open_raw(&self, raw: &[u8], id: PageId, buf: &mut PageBuf) -> Result<()> {
        if raw.len() != SEALED_PAGE {
            return Err(Error::Corruption(format!("encrypted page {id} has a wrong length")));
        }
        buf.copy_from_slice(&raw[NONCE..NONCE + PAGE_SIZE]);
        let nonce = raw[..NONCE].try_into().expect("24 bytes");
        let tag = raw[NONCE + PAGE_SIZE..].try_into().expect("16 bytes");
        match self.xaes.open(nonce, &id.to_le_bytes(), buf, tag) {
            true => Ok(()),
            false => Err(Error::Corruption(format!("encrypted page {id} was modified or damaged"))),
        }
    }

    /// Blok klucza otwierany tym hasłem.
    pub fn key_block(&self, password: &Password) -> Result<Box<PageBuf>> {
        if password.0.is_empty() {
            return Err(Error::PasswordRequired);
        }
        let mut b = Box::new([0u8; PAGE_SIZE]);
        b[OFF_TYPE] = PageType::Key as u8;
        b[8..16].copy_from_slice(MAGIC);
        for (off, v) in [(16, KEY_BLOCK_VERSION), (20, PAGE_SIZE as u32), (24, 1), (28, 1), (32, COST[0]), (36, COST[1]), (40, COST[2])] {
            put_u32(&mut b[..], off, v);
        }
        b[48..64].copy_from_slice(&random::<16>()?);
        let nonce = random::<NONCE>()?;
        b[64..88].copy_from_slice(&nonce);
        let mut key = self.key.clone();
        let tag = password_cipher(password, &b)?.seal(&nonce, &b[4..64], &mut key[..])?;
        b[88..120].copy_from_slice(&key[..]);
        b[120..136].copy_from_slice(&tag);
        seal(&mut b, KEY_PAGE);
        Ok(b)
    }

    /// Odczytuje klucz danych z (poprawnego) bloku klucza.
    pub fn unlock(block: &PageBuf, password: Option<&Password>) -> Result<Cipher> {
        let version = get_u32(block, 16);
        if version != KEY_BLOCK_VERSION {
            return Err(Error::Corruption(format!("unsupported format version {version}")));
        }
        if (get_u32(block, 20), get_u32(block, 24), get_u32(block, 28)) != (PAGE_SIZE as u32, 1, 1) {
            return Err(Error::Corruption("unsupported encryption settings".into()));
        }
        let password = password.filter(|p| !p.0.is_empty()).ok_or(Error::PasswordRequired)?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&block[88..120]);
        let nonce = block[64..88].try_into().expect("24 bytes");
        let tag = block[120..136].try_into().expect("16 bytes");
        match password_cipher(password, block)?.open(nonce, &block[4..64], &mut key[..], tag) {
            true => Ok(Cipher::new(key)),
            false => Err(Error::WrongPassword),
        }
    }
}

/// Czy to poprawny blok klucza?
pub fn is_key_block(b: &PageBuf) -> bool {
    b[OFF_TYPE] == PageType::Key as u8 && &b[8..16] == MAGIC && verify(b, KEY_PAGE)
}

/// Odtwarza uszkodzoną kopię bloku klucza z tej poprawnej: bez bloku klucza przepadłaby cała baza.
pub fn repair_key_blocks(db: &dyn Storage, good: &PageBuf) -> Result<()> {
    let mut copy = Box::new([0u8; PAGE_SIZE]);
    for off in [0, PAGE_SIZE as u64] {
        db.read_at(&mut copy[..], off)?;
        if *copy != *good {
            db.write_at(good, off)?;
            db.sync()?;
        }
    }
    Ok(())
}

/// Jak strony leżą na dysku: zwykłe albo zaszyfrowane.
pub enum Layout {
    Plain,
    Encrypted(Box<Cipher>),
}

/// Gdzie w pliku bazy jest strona, gdy strony mają `page_len` bajtów.
pub fn page_offset(page_len: usize, id: PageId) -> u64 {
    let start = if page_len == PAGE_SIZE { 0 } else { 2 * PAGE_SIZE as u64 };
    id.saturating_mul(page_len as u64).saturating_add(start)
}

/// Przepisuje do pliku bazy stronę w postaci dyskowej (z WAL), a blok klucza – obie kopie.
pub fn write_raw(db: &dyn Storage, id: PageId, raw: &[u8]) -> Result<()> {
    if id != KEY_PAGE {
        return Ok(db.write_at(raw, page_offset(raw.len(), id))?);
    }
    db.write_at(&raw[..PAGE_SIZE], 0)?;
    Ok(db.write_at(&raw[..PAGE_SIZE], PAGE_SIZE as u64)?)
}

impl Layout {
    /// Ile bajtów zajmuje strona na dysku.
    pub fn page_len(&self) -> usize {
        match self {
            Layout::Plain => PAGE_SIZE,
            Layout::Encrypted(_) => SEALED_PAGE,
        }
    }

    /// Zapisuje do `out` (długości `page_len`) dyskową postać strony.
    pub fn encode(&self, id: PageId, page: &PageBuf, out: &mut [u8]) -> Result<()> {
        match self {
            Layout::Encrypted(c) if id != KEY_PAGE => {
                let nonce = random::<NONCE>()?;
                out[..NONCE].copy_from_slice(&nonce);
                out[NONCE..NONCE + PAGE_SIZE].copy_from_slice(page);
                let tag = c.xaes.seal(&nonce, &id.to_le_bytes(), &mut out[NONCE..NONCE + PAGE_SIZE])?;
                out[NONCE + PAGE_SIZE..].copy_from_slice(&tag);
            }
            _ => out[..PAGE_SIZE].copy_from_slice(page),
        }
        Ok(())
    }

    /// Czyta stronę zapisaną pod `off` (w pliku bazy albo w WAL) i sprawdza jej poprawność.
    pub fn read(&self, file: &dyn Storage, off: u64, id: PageId, buf: &mut PageBuf) -> Result<()> {
        match self {
            Layout::Plain => Ok(file.read_at(buf, off)?),
            Layout::Encrypted(c) => c.read(file, off, id, buf),
        }
    }

    /// Strona z postaci dyskowej w pamięci (np. ramka segmentu archiwum WAL); bez sprawdzania sumy kontrolnej.
    pub fn decode(&self, id: PageId, raw: &[u8], buf: &mut PageBuf) -> Result<()> {
        match self {
            Layout::Plain if raw.len() == PAGE_SIZE => {
                buf.copy_from_slice(raw);
                Ok(())
            }
            Layout::Plain => Err(Error::Corruption(format!("page {id} has a wrong length"))),
            Layout::Encrypted(c) => c.open_raw(raw, id, buf),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wektory testowe ze specyfikacji (<https://c2sp.org/XAES-256-GCM>), po jednym dla każdej
    /// wartości najwyższego bitu przy liczeniu `k1`.
    #[test]
    fn xaes_matches_specification() {
        let nonce = b"ABCDEFGHIJKLMNOPQRSTUVWX";
        for (key, aad, want) in [
            (1, "", "ce546ef63c9cc60765923609b33a9a1974e96e52daf2fcf7075e2271"),
            (3, "c2sp.org/XAES-256-GCM", "986ec1832593df5443a179437fd083bf3fdb41abd740a21f71eb769d"),
        ] {
            let x = Xaes::new(&[key; 32]);
            let mut data = *b"XAES-256-GCM";
            let tag = x.seal(nonce, aad.as_bytes(), &mut data).unwrap();
            let hex: String = data.iter().chain(&tag).map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, want);
            assert!(x.open(nonce, aad.as_bytes(), &mut data, &tag));
            assert_eq!(&data, b"XAES-256-GCM");
        }
    }
}
