//! Bufor dla strumieniowych wartości BLOB (0.16.0, krok 28d).
//!
//! Małe wartości (do [`SPILL_THRESHOLD`]) leżą w pamięci (`Vec<u8>`). Większe trafiają do pliku
//! tymczasowego w blokach po 64 KiB; dla bazy zaszyfrowanej każdy blok jest szyfrowany osobnym
//! losowym nonce (XAES-256-GCM z kluczem sesyjnym), więc nadpisanie części bloku nigdy nie
//! powtarza nonce. Plik tymczasowy jest zawsze usuwany przy [`Drop`].

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use crate::sync::atomic::{AtomicU64, Ordering};

use crate::crypto::Cipher;
use crate::error::{Error, Result, sql_err};

/// Próg przejścia z pamięci do pliku tymczasowego (2 MiB).
pub const SPILL_THRESHOLD: usize = 2 * 1024 * 1024;
/// Logiczny rozmiar bloku szyfrowanego pliku tymczasowego.
const BLOCK_SIZE: usize = 64 * 1024;
/// Rozmiar bloku po zaszyfrowaniu: nonce (24 B) + dane (64 KiB) + tag GCM (16 B).
const SEALED_BLOCK: usize = BLOCK_SIZE + 40;

static NEXT_BLOB_FILE: AtomicU64 = AtomicU64::new(1);

enum Store {
    Memory(Vec<u8>),
    Plain { file: File, path: PathBuf, len: u64 },
    Encrypted { file: File, path: PathBuf, cipher: Box<Cipher>, len: u64, blocks: u64 },
}

/// Bufor odczytu/zapisu dużej wartości binarnej po stronie rdzenia.
pub struct BlobBuffer {
    store: Store,
    encrypted: bool,
    threshold: usize,
}

impl std::fmt::Debug for BlobBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobBuffer").field("encrypted", &self.encrypted).finish_non_exhaustive()
    }
}

fn create_temp_file() -> Result<(File, PathBuf)> {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    loop {
        let seq = NEXT_BLOB_FILE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("jadeite-blob-{pid}-{seq:x}.tmp"));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::Io(e)),
        }
    }
}

fn out_of_range(pos: u64, len: u64) -> Error {
    sql_err("22023", format!("The position is out of range: {pos}, length: {len}."))
}

fn read_exact_at(file: &mut File, offset: u64, dst: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset)).map_err(Error::Io)?;
    file.read_exact(dst).map_err(Error::Io)
}

fn write_all_at(file: &mut File, offset: u64, src: &[u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset)).map_err(Error::Io)?;
    file.write_all(src).map_err(Error::Io)
}

fn read_enc_block(file: &mut File, cipher: &Cipher, block_idx: u64, blocks: u64) -> Result<Vec<u8>> {
    if block_idx >= blocks {
        return Ok(vec![0u8; BLOCK_SIZE]);
    }
    let mut sealed = vec![0u8; SEALED_BLOCK];
    read_exact_at(file, block_idx * SEALED_BLOCK as u64, &mut sealed)?;
    let plain = cipher.open_chunk(block_idx, &sealed)?;
    if plain.len() != BLOCK_SIZE {
        return Err(Error::Corruption("encrypted temporary blob block has a wrong length".into()));
    }
    Ok(plain)
}

fn write_enc_block(file: &mut File, cipher: &Cipher, block_idx: u64, plain: &[u8]) -> Result<()> {
    debug_assert_eq!(plain.len(), BLOCK_SIZE);
    let sealed = cipher.seal_chunk(block_idx, plain)?;
    write_all_at(file, block_idx * SEALED_BLOCK as u64, &sealed)
}

impl BlobBuffer {
    pub fn new(encrypted: bool) -> Self {
        Self::with_threshold(encrypted, SPILL_THRESHOLD)
    }

    pub fn with_threshold(encrypted: bool, threshold: usize) -> Self {
        BlobBuffer { store: Store::Memory(Vec::new()), encrypted, threshold }
    }

    /// Tworzy bufor z gotowego wektora bez kopiowania; jeśli przekracza próg, od razu przelewa na dysk.
    pub fn from_vec(data: Vec<u8>, encrypted: bool) -> Result<Self> {
        let mut buf = BlobBuffer { store: Store::Memory(data), encrypted, threshold: SPILL_THRESHOLD };
        if buf.len() > buf.threshold as u64 {
            buf.spill()?;
        }
        Ok(buf)
    }

    pub fn len(&self) -> u64 {
        match &self.store {
            Store::Memory(v) => v.len() as u64,
            Store::Plain { len, .. } | Store::Encrypted { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn spill(&mut self) -> Result<()> {
        let (len, data_ref) = match &self.store {
            Store::Memory(v) => (v.len() as u64, v.as_slice()),
            _ => return Ok(()),
        };
        let (mut file, path) = create_temp_file()?;
        if self.encrypted {
            let cipher = match Cipher::generate() {
                Ok(c) => Box::new(c),
                Err(e) => {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
            };
            let mut blocks = 0u64;
            let mut block = vec![0u8; BLOCK_SIZE];
            for chunk in data_ref.chunks(BLOCK_SIZE) {
                block[..chunk.len()].copy_from_slice(chunk);
                if chunk.len() < BLOCK_SIZE {
                    block[chunk.len()..].fill(0);
                }
                if let Err(e) = write_enc_block(&mut file, &cipher, blocks, &block) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                blocks += 1;
            }
            self.store = Store::Encrypted { file, path, cipher, len, blocks };
        } else {
            if let Err(e) = write_all_at(&mut file, 0, data_ref) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
            self.store = Store::Plain { file, path, len };
        }
        Ok(())
    }

    /// Odczytuje do `len` bajtów zaczynając od `offset`. Poza końcem zwraca pusty wektor.
    pub fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let total = self.len();
        if offset >= total || len == 0 {
            return Ok(Vec::new());
        }
        let take = (total - offset).min(len as u64) as usize;
        match &mut self.store {
            Store::Memory(v) => {
                let start = offset as usize;
                Ok(v[start..start + take].to_vec())
            }
            Store::Plain { file, .. } => {
                let mut out = vec![0u8; take];
                read_exact_at(file, offset, &mut out)?;
                Ok(out)
            }
            Store::Encrypted { file, cipher, blocks, .. } => {
                let mut out = Vec::with_capacity(take);
                let mut pos = offset;
                let mut left = take;
                while left > 0 {
                    let bidx = pos / BLOCK_SIZE as u64;
                    let boff = (pos % BLOCK_SIZE as u64) as usize;
                    let plain = read_enc_block(file, cipher, bidx, *blocks)?;
                    let n = (BLOCK_SIZE - boff).min(left);
                    out.extend_from_slice(&plain[boff..boff + n]);
                    pos += n as u64;
                    left -= n;
                }
                Ok(out)
            }
        }
    }

    /// Zapisuje `data` od `offset` (dozwolone `offset == len()`). Zwraca nową długość bufora.
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<u64> {
        let cur_len = self.len();
        if offset > cur_len {
            return Err(out_of_range(offset, cur_len));
        }
        let end = offset.saturating_add(data.len() as u64);
        if end > crate::MAX_VALUE_SIZE as u64 {
            return Err(Error::ValueTooLarge {
                len: usize::try_from(end).unwrap_or(usize::MAX),
                max: crate::MAX_VALUE_SIZE,
            });
        }
        if data.is_empty() {
            return Ok(cur_len);
        }
        let new_len = cur_len.max(end);
        if matches!(self.store, Store::Memory(_)) && new_len > self.threshold as u64 {
            self.spill()?;
        }
        match &mut self.store {
            Store::Memory(v) => {
                let start = offset as usize;
                let end_u = end as usize;
                if end_u > v.len() {
                    v.resize(end_u, 0);
                }
                v[start..end_u].copy_from_slice(data);
            }
            Store::Plain { file, len, .. } => {
                write_all_at(file, offset, data)?;
                *len = new_len;
            }
            Store::Encrypted { file, cipher, len, blocks, .. } => {
                let mut pos = offset;
                let mut src = data;
                while !src.is_empty() {
                    let bidx = pos / BLOCK_SIZE as u64;
                    let boff = (pos % BLOCK_SIZE as u64) as usize;
                    let take = (BLOCK_SIZE - boff).min(src.len());
                    let mut plain = if take == BLOCK_SIZE {
                        vec![0u8; BLOCK_SIZE]
                    } else {
                        read_enc_block(file, cipher, bidx, *blocks)?
                    };
                    plain[boff..boff + take].copy_from_slice(&src[..take]);
                    write_enc_block(file, cipher, bidx, &plain)?;
                    if bidx >= *blocks {
                        *blocks = bidx + 1;
                    }
                    pos += take as u64;
                    src = &src[take..];
                }
                *len = new_len;
            }
        }
        Ok(new_len)
    }

    /// Przycina bufor do `new_len` (nie może przekroczyć bieżącej długości).
    pub fn truncate(&mut self, new_len: u64) -> Result<()> {
        let cur_len = self.len();
        if new_len > cur_len {
            return Err(out_of_range(new_len, cur_len));
        }
        if new_len == cur_len {
            return Ok(());
        }
        match &mut self.store {
            Store::Memory(v) => v.truncate(new_len as usize),
            Store::Plain { file, len, .. } => {
                file.set_len(new_len).map_err(Error::Io)?;
                *len = new_len;
            }
            Store::Encrypted { file, cipher, len, blocks, .. } => {
                let keep_blocks = new_len.div_ceil(BLOCK_SIZE as u64);
                let tail = (new_len % BLOCK_SIZE as u64) as usize;
                if tail != 0 {
                    let bidx = keep_blocks - 1;
                    let mut plain = read_enc_block(file, cipher, bidx, *blocks)?;
                    plain[tail..].fill(0);
                    write_enc_block(file, cipher, bidx, &plain)?;
                }
                file.set_len(keep_blocks * SEALED_BLOCK as u64).map_err(Error::Io)?;
                *blocks = keep_blocks;
                *len = new_len;
            }
        }
        Ok(())
    }

    /// Zwraca całą zawartość bufora jako `Vec<u8>`.
    pub fn read_all(&mut self) -> Result<Vec<u8>> {
        let total = self.len();
        if total > crate::MAX_VALUE_SIZE as u64 {
            return Err(Error::ValueTooLarge { len: usize::MAX, max: crate::MAX_VALUE_SIZE });
        }
        self.read_at(0, total as usize)
    }

    #[cfg(test)]
    fn temp_path(&self) -> Option<PathBuf> {
        match &self.store {
            Store::Memory(_) => None,
            Store::Plain { path, .. } | Store::Encrypted { path, .. } => Some(path.clone()),
        }
    }
}

impl Drop for BlobBuffer {
    fn drop(&mut self) {
        let path = match &mut self.store {
            Store::Memory(_) => return,
            Store::Plain { path, .. } | Store::Encrypted { path, .. } => path.clone(),
        };
        self.store = Store::Memory(Vec::new());
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_plain_and_encrypted_roundtrip() {
        for encrypted in [false, true] {
            let mut b = BlobBuffer::with_threshold(encrypted, 4096);
            let marker = b"SECRET_PLAINTEXT_MARKER_1234567890";
            let mut data = vec![0xABu8; BLOCK_SIZE + 5000];
            data[..marker.len()].copy_from_slice(marker);
            assert_eq!(b.write_at(0, &data[..3000]).unwrap(), 3000);
            assert!(b.temp_path().is_none());
            // przekroczenie progu -> plik tymczasowy
            assert_eq!(b.write_at(3000, &data[3000..]).unwrap(), data.len() as u64);
            let path = b.temp_path().expect("expected spilled temp file");
            assert!(path.exists());
            if encrypted {
                let raw = std::fs::read(&path).unwrap();
                assert!(!raw.windows(marker.len()).any(|w| w == marker));
            }
            // nadpisanie przez granicę bloku 64 KiB
            let patch = vec![0x55u8; 4096];
            let patch_off = BLOCK_SIZE as u64 - 1000;
            b.write_at(patch_off, &patch).unwrap();
            data[patch_off as usize..patch_off as usize + patch.len()].copy_from_slice(&patch);
            assert_eq!(b.read_at(patch_off - 50, patch.len() + 100).unwrap(), data[patch_off as usize - 50..patch_off as usize + patch.len() + 50]);
            assert_eq!(b.read_all().unwrap(), data);
            // truncate w środku bloku
            let cut = BLOCK_SIZE as u64 + 123;
            b.truncate(cut).unwrap();
            data.truncate(cut as usize);
            assert_eq!(b.len(), cut);
            assert_eq!(b.read_all().unwrap(), data);
            assert!(b.read_at(cut, 10).unwrap().is_empty());
            assert!(matches!(b.write_at(cut + 1, b"x"), Err(Error::Sql(_))));
            assert!(matches!(b.truncate(cut + 1), Err(Error::Sql(_))));
            drop(b);
            assert!(!path.exists(), "temp blob file should be deleted on drop");
        }
    }

    #[test]
    fn enforces_max_value_size() {
        let mut b = BlobBuffer::new(false);
        assert!(matches!(b.write_at(0, b"a"), Ok(1)));
        let mut b2 = BlobBuffer::from_vec(vec![1u8; 16], false).unwrap();
        assert_eq!(b2.len(), 16);
        assert!(matches!(b2.write_at(17, b"x"), Err(Error::Sql(_))));
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn env_u64(name: &str) -> Option<u64> {
        std::env::var(name).ok().and_then(|v| v.parse().ok())
    }

    #[test]
    fn fuzz_blob_buffer_and_encrypted_corruption() {
        let rounds = env_u64("JADEITE_BLOB_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 100 } else { 1000 });
        let seed = env_u64("JADEITE_BLOB_SEED").unwrap_or(0);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

        // 1. Model-checked losowe operacje write_at/read_at/truncate przez granicę pamięci i bloków 64 KiB.
        for encrypted in [false, true] {
            let mut b = BlobBuffer::with_threshold(encrypted, 1024);
            let mut model: Vec<u8> = Vec::new();
            let mut seen_path = None;
            let ops = (rounds / 2).clamp(40, 400);
            for _ in 0..ops {
                if let Some(p) = b.temp_path() {
                    seen_path = Some(p.to_path_buf());
                }
                match rng.below(10) {
                    0..=4 => {
                        let pos = if model.is_empty() { 0 } else { rng.below(model.len() + 1) };
                        let len = 1 + rng.below(if pos > BLOCK_SIZE - 512 && pos < BLOCK_SIZE + 512 { 4096 } else { 20_000 });
                        let data: Vec<u8> = (0..len).map(|i| (rng.next() as u8).wrapping_add(i as u8)).collect();
                        let new_len = b.write_at(pos as u64, &data).unwrap();
                        let end = pos + len;
                        if end > model.len() {
                            model.resize(end, 0);
                        }
                        model[pos..end].copy_from_slice(&data);
                        assert_eq!(new_len, model.len() as u64);
                    }
                    5..=7 => {
                        let pos = if model.is_empty() { 0 } else { rng.below(model.len() + 16) };
                        let want = rng.below(10_000);
                        let got = b.read_at(pos as u64, want).unwrap();
                        let expected = if pos >= model.len() { &[] } else { &model[pos..(pos + want).min(model.len())] };
                        assert_eq!(got.as_slice(), expected);
                    }
                    8 => {
                        let cut = if model.is_empty() { 0 } else { rng.below(model.len() + 1) };
                        b.truncate(cut as u64).unwrap();
                        model.truncate(cut);
                        assert_eq!(b.len(), model.len() as u64);
                    }
                    _ => {
                        assert_eq!(b.read_all().unwrap(), model);
                    }
                }
            }
            assert_eq!(b.read_all().unwrap(), model);
            drop(b);
            if let Some(p) = seen_path {
                assert!(!p.exists(), "blob temp file leaked");
            }
        }

        // 2. Uszkodzenia zaszyfrowanego pliku tymczasowego -> Err, bez paniki i bez wycieku.
        let corrupt_rounds = (rounds / 10).clamp(20, 150);
        for _ in 0..corrupt_rounds {
            let mut b = BlobBuffer::with_threshold(true, 1024);
            let data: Vec<u8> = (0..(BLOCK_SIZE + 5000)).map(|i| (i * 31) as u8).collect();
            b.write_at(0, &data).unwrap();
            let path = b.temp_path().expect("expected temp file").to_path_buf();
            let mut raw = std::fs::read(&path).unwrap();
            if rng.below(3) == 0 {
                let cut = rng.below(raw.len());
                raw.truncate(cut);
            } else {
                let pos = rng.below(raw.len());
                raw[pos] ^= 1 << rng.below(8);
            }
            std::fs::write(&path, &raw).unwrap();
            assert!(b.read_all().is_err());
            let _ = b.read_at(0, 100);
            let _ = b.read_at(BLOCK_SIZE as u64, 100);
            drop(b);
            assert!(!path.exists(), "corrupted blob temp file leaked");
        }
    }
}
