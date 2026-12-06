//! Dziennik zapisu z wyprzedzeniem (write-ahead log, WAL) – plik `<baza>-wal`.
//!
//! Commit nie zmienia pliku bazy: dopisuje pełne obrazy zmienionych stron na koniec WAL,
//! a ostatnia ramka transakcji ma znacznik „commit”. Odczyt strony najpierw sprawdza,
//! czy w WAL jest jej nowsza wersja. Checkpoint kopiuje strony z WAL do pliku bazy
//! i czyści WAL. Po awarii odtwarzanie bierze tylko pełne, zatwierdzone transakcje.
//!
//! ```text
//! nagłówek (32 B): magic "JDTWAL\0\0" | 8 wersja u32 | 12 rozmiar strony u32 | 16 sól u64
//!                  | 24 CRC32C bajtów 0..24 u32 | 28 zarezerwowane
//! ramka (24 B + strona): 0 numer strony u64 | 8 flagi u32 (1 = commit) | 12 suma u32
//!                  | 16 sól u64 | 24 obraz strony (4096 B)
//! ```
//!
//! Suma ramki jest **łańcuchowa**: CRC32C liczona od sumy poprzedniej ramki przez nagłówek
//! ramki (bez pola sumy) i stronę; pierwsza ramka zaczyna od CRC soli. Rozdarty zapis albo
//! ramka ze starego, już skopiowanego dziennika (inna sól) przerywa łańcuch – odtwarzanie
//! zatrzymuje się tam i bierze wszystko do ostatniego pełnego commitu przed tym miejscem.

use crate::error::Result;
use crate::page::*;
use crate::storage::Storage;

const MAGIC: &[u8; 8] = b"JDTWAL\0\0";
const VERSION: u32 = 1;
pub const WAL_HDR: u64 = 32;
const FRAME_HDR: usize = 24;
pub const FRAME_SIZE: u64 = (FRAME_HDR + PAGE_SIZE) as u64;
const FLAG_COMMIT: u32 = 1;
/// Ile ramek zbieramy w pamięci przed jednym zapisem (1 MiB).
const BATCH: usize = 256;

pub(crate) struct Wal {
    file: Box<dyn Storage>,
    salt: u64,
    /// Miejsce następnego zapisu i suma łańcuchowa do tego miejsca.
    end: u64,
    crc: u32,
    /// To samo w chwili ostatniego commitu – tu wraca rollback.
    committed_end: u64,
    committed_crc: u32,
    /// Strony zatwierdzone w WAL: numer → offset najnowszej ramki.
    index: PageMap<u64>,
    /// Strony bieżącej transakcji wypchnięte z cache (jeszcze niezatwierdzone).
    pending: PageMap<u64>,
}

fn seed(salt: u64) -> u32 {
    crc32c::crc32c(&salt.to_le_bytes())
}

/// Suma ramki: poprzednia suma + nagłówek ramki bez pola sumy + strona.
fn chain(prev: u32, frame: &[u8]) -> u32 {
    let c = crc32c::crc32c_append(prev, &frame[0..12]);
    crc32c::crc32c_append(c, &frame[16..])
}

/// Sól z poprawnego nagłówka albo `None`.
fn parse_header(h: &[u8]) -> Option<u64> {
    let ok = &h[0..8] == MAGIC
        && get_u32(h, 8) == VERSION
        && get_u32(h, 12) == PAGE_SIZE as u32
        && get_u32(h, 24) == crc32c::crc32c(&h[0..24]);
    ok.then(|| get_u64(h, 16))
}

impl Wal {
    /// Otwiera WAL i odtwarza z niego zatwierdzone transakcje (tylko w pamięci – kopiowanie
    /// do pliku bazy robi checkpoint).
    pub fn open(mut file: Box<dyn Storage>) -> Result<Wal> {
        let size = file.size()?;
        let mut hdr = [0u8; WAL_HDR as usize];
        let salt = if size >= WAL_HDR {
            file.read_at(&mut hdr, 0)?;
            parse_header(&hdr)
        } else {
            None
        };
        let mut wal = Wal {
            file,
            salt: salt.unwrap_or(0),
            end: WAL_HDR,
            crc: 0,
            committed_end: WAL_HDR,
            committed_crc: 0,
            index: PageMap::default(),
            pending: PageMap::default(),
        };
        match salt {
            // Brak lub uszkodzony nagłówek: nagłówek zapisujemy tylko przy resecie, a reset jest
            // dopiero po pełnym checkpoincie – w takim WAL nie ma nic, czego brakuje w bazie.
            None => wal.reset()?,
            Some(_) => wal.recover(size)?,
        }
        Ok(wal)
    }

    fn recover(&mut self, size: u64) -> Result<()> {
        let mut crc = seed(self.salt);
        self.committed_crc = crc;
        let mut off = WAL_HDR;
        let mut frame = vec![0u8; FRAME_SIZE as usize];
        let mut tx = Vec::new();
        while off + FRAME_SIZE <= size {
            self.file.read_at(&mut frame, off)?;
            if get_u64(&frame, 16) != self.salt {
                break;
            }
            let c = chain(crc, &frame);
            if c != get_u32(&frame, 12) {
                break;
            }
            tx.push((get_u64(&frame, 0), off));
            crc = c;
            off += FRAME_SIZE;
            if get_u32(&frame, 8) & FLAG_COMMIT != 0 {
                self.index.extend(tx.drain(..));
                self.committed_end = off;
                self.committed_crc = crc;
            }
        }
        self.end = self.committed_end;
        self.crc = self.committed_crc;
        Ok(())
    }

    /// Czyści WAL (po checkpoincie): nowa sól unieważnia wszystkie stare ramki.
    pub fn reset(&mut self) -> Result<()> {
        self.salt = if self.salt != 0 {
            self.salt.wrapping_add(1).max(1)
        } else {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            t.map(|d| d.as_nanos() as u64).unwrap_or(1) | 1
        };
        let mut h = [0u8; WAL_HDR as usize];
        h[0..8].copy_from_slice(MAGIC);
        put_u32(&mut h, 8, VERSION);
        put_u32(&mut h, 12, PAGE_SIZE as u32);
        put_u64(&mut h, 16, self.salt);
        let c = crc32c::crc32c(&h[0..24]);
        put_u32(&mut h, 24, c);
        self.file.write_at(&h, 0)?;
        self.file.set_len(WAL_HDR)?;
        self.file.sync()?;
        self.index.clear();
        self.pending.clear();
        self.end = WAL_HDR;
        self.committed_end = WAL_HDR;
        self.crc = seed(self.salt);
        self.committed_crc = self.crc;
        Ok(())
    }

    /// Dopisuje ramki stron. Przy `commit` ostatnia ramka dostaje znacznik commitu.
    /// Strony muszą być już zapieczętowane (suma strony policzona).
    pub fn append(&mut self, pages: &[(PageId, &PageBuf)], commit: bool) -> Result<()> {
        let mut buf = Vec::with_capacity(pages.len().min(BATCH) * FRAME_SIZE as usize);
        let (mut end, mut crc) = (self.end, self.crc);
        let mut written = Vec::with_capacity(pages.len());
        for (i, &(id, page)) in pages.iter().enumerate() {
            let at = buf.len();
            buf.resize(at + FRAME_SIZE as usize, 0);
            let frame = &mut buf[at..];
            put_u64(frame, 0, id);
            put_u32(frame, 8, if commit && i + 1 == pages.len() { FLAG_COMMIT } else { 0 });
            put_u64(frame, 16, self.salt);
            frame[FRAME_HDR..].copy_from_slice(page);
            crc = chain(crc, frame);
            put_u32(frame, 12, crc);
            written.push((id, end + at as u64));
            if buf.len() >= BATCH * FRAME_SIZE as usize {
                self.file.write_at(&buf, end)?;
                end += buf.len() as u64;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            self.file.write_at(&buf, end)?;
            end += buf.len() as u64;
        }
        self.end = end;
        self.crc = crc;
        self.pending.extend(written);
        Ok(())
    }

    /// Po udanym zapisie (i fsync w trybie `Full`) ramki transakcji stają się zatwierdzone.
    pub fn mark_committed(&mut self) {
        self.index.extend(self.pending.drain());
        self.committed_end = self.end;
        self.committed_crc = self.crc;
    }

    /// Porzuca niezatwierdzone ramki; następny zapis je nadpisze.
    pub fn rollback(&mut self) {
        self.pending.clear();
        self.end = self.committed_end;
        self.crc = self.committed_crc;
    }

    pub fn sync(&mut self) -> Result<()> {
        Ok(self.file.sync()?)
    }

    /// Offset najnowszej wersji strony w WAL i czy jest niezatwierdzona.
    pub fn lookup(&self, id: PageId) -> Option<(u64, bool)> {
        if let Some(&off) = self.pending.get(&id) {
            return Some((off, true));
        }
        self.index.get(&id).map(|&off| (off, false))
    }

    pub fn read_page(&mut self, off: u64, buf: &mut PageBuf) -> Result<()> {
        Ok(self.file.read_at(buf, off + FRAME_HDR as u64)?)
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Liczba zatwierdzonych ramek (miara rozmiaru WAL do decyzji o checkpoincie).
    pub fn committed_frames(&self) -> u64 {
        (self.committed_end - WAL_HDR) / FRAME_SIZE
    }

    /// Zatwierdzone strony (numer, offset ramki), posortowane po numerze strony.
    pub fn committed_pages(&self) -> Vec<(PageId, u64)> {
        let mut v: Vec<_> = self.index.iter().map(|(&id, &off)| (id, off)).collect();
        v.sort_unstable();
        v
    }
}
