//! Dziennik zapisu z wyprzedzeniem (write-ahead log, WAL) – plik `<baza>-wal`.
//!
//! Commit nie zmienia pliku bazy: dopisuje pełne obrazy zmienionych stron na koniec WAL,
//! a ostatnia ramka transakcji ma znacznik „commit”. Odczyt strony najpierw sprawdza,
//! czy w WAL jest jej wersja widoczna dla danego snapshotu. Checkpoint kopiuje strony z WAL
//! do pliku bazy i czyści WAL. Po awarii odtwarzanie bierze tylko pełne, zatwierdzone transakcje.
//!
//! ```text
//! nagłówek (32 B): magic "JDTWAL\0\0" | 8 wersja u32 | 12 rozmiar strony na dysku u32 | 16 sól u64
//!                  | 24 CRC32C bajtów 0..24 u32 | 28 zarezerwowane
//! ramka (24 B + strona): 0 numer strony u64 | 8 flagi u32 (1 = commit) | 12 suma u32
//!                  | 16 sól u64 | 24 obraz strony (4096 B, zaszyfrowany 4136 B)
//! ```
//!
//! Suma ramki jest **łańcuchowa**: CRC32C liczona od sumy poprzedniej ramki przez nagłówek
//! ramki (bez pola sumy) i stronę; pierwsza ramka zaczyna od CRC soli. Rozdarty zapis albo
//! ramka ze starego, już skopiowanego dziennika (inna sól) przerywa łańcuch – odtwarzanie
//! zatrzymuje się tam i bierze wszystko do ostatniego pełnego commitu przed tym miejscem.
//!
//! Plik WAL jest współdzielony (czytelnicy czytają z niego ramki), a stan dopisywania
//! ([`WalWriter`]) należy wyłącznie do bieżącego pisarza.
//!
//! Każda ramka dostaje **LSN** (log sequence number) – globalny, rosnący numer, który nie
//! wraca do zera po resecie pliku. Snapshot czytelnika to LSN ostatniego widocznego commitu.

use crate::crypto::{Layout, SEALED_PAGE};
use crate::error::Result;
use crate::page::*;
use crate::storage::Storage;

const MAGIC: &[u8; 8] = b"JDTWAL\0\0";
const VERSION: u32 = 1;
pub const WAL_HDR: u64 = 32;
/// Nagłówek ramki; za nim leży strona.
pub const FRAME_HDR: usize = 24;
const FLAG_COMMIT: u32 = 1;
/// Ile ramek zbieramy w pamięci przed jednym zapisem (1 MiB).
const BATCH: usize = 256;

/// Ramka zapisana w WAL: strona, offset w pliku, LSN.
#[derive(Debug, Clone, Copy)]
pub struct FrameRef {
    pub page: PageId,
    pub off: u64,
    pub lsn: u64,
}

/// Stan dopisywania do WAL (należy do pisarza).
pub(crate) struct WalWriter {
    /// Ile bajtów zajmuje strona w ramce.
    page_len: usize,
    salt: u64,
    /// Miejsce następnego zapisu i suma łańcuchowa do tego miejsca.
    end: u64,
    crc: u32,
    /// To samo w chwili ostatniego commitu – tu wraca rollback.
    committed_end: u64,
    committed_crc: u32,
    /// LSN następnej ramki (rośnie zawsze, także po rollbacku i resecie).
    next_lsn: u64,
    /// Strony bieżącej transakcji wypchnięte z pamięci pisarza (jeszcze niezatwierdzone).
    pub pending: PageMap<FrameRef>,
}

fn seed(salt: u64) -> u32 {
    crc32c::crc32c(&salt.to_le_bytes())
}

/// Suma ramki: poprzednia suma + nagłówek ramki bez pola sumy + strona.
fn chain(prev: u32, frame: &[u8]) -> u32 {
    let c = crc32c::crc32c_append(prev, &frame[0..12]);
    crc32c::crc32c_append(c, &frame[16..])
}

/// Sól i rozmiar strony z poprawnego nagłówka albo `None`.
fn parse_header(h: &[u8]) -> Option<(u64, usize)> {
    let page_len = get_u32(h, 12) as usize;
    let ok = &h[0..8] == MAGIC
        && get_u32(h, 8) == VERSION
        && [PAGE_SIZE, SEALED_PAGE].contains(&page_len)
        && get_u32(h, 24) == crc32c::crc32c(&h[0..24]);
    ok.then(|| (get_u64(h, 16), page_len))
}

impl WalWriter {
    /// Otwiera WAL. Zwraca stan pisarza i zatwierdzone ramki z pliku (w kolejności zapisu)
    /// – po awarii trzeba je skopiować do pliku bazy, zanim WAL zostanie wyczyszczony.
    pub fn open(file: &dyn Storage) -> Result<(WalWriter, Vec<(PageId, u64)>)> {
        let size = file.size()?;
        let mut hdr = [0u8; WAL_HDR as usize];
        let found = if size >= WAL_HDR {
            file.read_at(&mut hdr, 0)?;
            parse_header(&hdr)
        } else {
            None
        };
        let mut w = WalWriter {
            page_len: found.map_or(PAGE_SIZE, |f| f.1),
            salt: found.map_or(0, |f| f.0),
            end: WAL_HDR,
            crc: 0,
            committed_end: WAL_HDR,
            committed_crc: 0,
            next_lsn: 1,
            pending: PageMap::default(),
        };
        let mut committed = Vec::new();
        match found {
            // Brak lub uszkodzony nagłówek: nagłówek zapisujemy tylko przy resecie, a reset jest
            // dopiero po pełnym checkpoincie – w takim WAL nie ma nic, czego brakuje w bazie.
            None => w.reset(file)?,
            Some(_) => committed = w.recover(file, size)?,
        }
        Ok((w, committed))
    }

    pub fn page_len(&self) -> usize {
        self.page_len
    }

    fn frame_size(&self) -> usize {
        FRAME_HDR + self.page_len
    }

    /// Przechodzi na inny rozmiar strony (WAL bez ramek, np. nowej zaszyfrowanej bazy).
    pub fn set_page_len(&mut self, file: &dyn Storage, page_len: usize) -> Result<()> {
        if page_len != self.page_len {
            self.page_len = page_len;
            self.reset(file)?;
        }
        Ok(())
    }

    fn recover(&mut self, file: &dyn Storage, size: u64) -> Result<Vec<(PageId, u64)>> {
        let mut crc = seed(self.salt);
        self.committed_crc = crc;
        let mut off = WAL_HDR;
        let mut frame = vec![0u8; self.frame_size()];
        let (mut tx, mut committed) = (Vec::new(), Vec::new());
        while off + frame.len() as u64 <= size {
            file.read_at(&mut frame, off)?;
            if get_u64(&frame, 16) != self.salt {
                break;
            }
            let c = chain(crc, &frame);
            if c != get_u32(&frame, 12) {
                break;
            }
            tx.push((get_u64(&frame, 0), off));
            crc = c;
            off += frame.len() as u64;
            if get_u32(&frame, 8) & FLAG_COMMIT != 0 {
                committed.append(&mut tx);
                self.committed_end = off;
                self.committed_crc = crc;
            }
        }
        self.end = self.committed_end;
        self.crc = self.committed_crc;
        Ok(committed)
    }

    /// Czyści WAL (po pełnym checkpoincie): nowa sól unieważnia wszystkie stare ramki.
    pub fn reset(&mut self, file: &dyn Storage) -> Result<()> {
        self.salt = if self.salt != 0 {
            self.salt.wrapping_add(1).max(1)
        } else {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            t.map(|d| d.as_nanos() as u64).unwrap_or(1) | 1
        };
        let mut h = [0u8; WAL_HDR as usize];
        h[0..8].copy_from_slice(MAGIC);
        put_u32(&mut h, 8, VERSION);
        put_u32(&mut h, 12, self.page_len as u32);
        put_u64(&mut h, 16, self.salt);
        let c = crc32c::crc32c(&h[0..24]);
        put_u32(&mut h, 24, c);
        file.write_at(&h, 0)?;
        file.set_len(WAL_HDR)?;
        file.sync()?;
        self.pending.clear();
        self.end = WAL_HDR;
        self.committed_end = WAL_HDR;
        self.crc = seed(self.salt);
        self.committed_crc = self.crc;
        Ok(())
    }

    /// Dopisuje ramki stron. Przy `commit` ostatnia ramka dostaje znacznik commitu, a wynik
    /// to wszystkie ramki transakcji (wcześniej wypchnięte + nowe) w kolejności LSN.
    /// Bez `commit` ramki trafiają do `pending`. Strony muszą być zapieczętowane.
    pub fn append(&mut self, file: &dyn Storage, layout: &Layout, pages: &[(PageId, &PageBuf)], commit: bool) -> Result<Vec<FrameRef>> {
        let size = self.frame_size();
        let mut buf = Vec::with_capacity(pages.len().min(BATCH) * size);
        let (mut end, mut crc, mut lsn) = (self.end, self.crc, self.next_lsn);
        let mut written = Vec::with_capacity(pages.len());
        for (i, &(id, page)) in pages.iter().enumerate() {
            let at = buf.len();
            buf.resize(at + size, 0);
            let frame = &mut buf[at..];
            put_u64(frame, 0, id);
            put_u32(frame, 8, if commit && i + 1 == pages.len() { FLAG_COMMIT } else { 0 });
            put_u64(frame, 16, self.salt);
            layout.encode(id, page, &mut frame[FRAME_HDR..])?;
            crc = chain(crc, frame);
            put_u32(frame, 12, crc);
            written.push(FrameRef { page: id, off: end + at as u64, lsn });
            lsn += 1;
            if buf.len() >= BATCH * size {
                file.write_at(&buf, end)?;
                end += buf.len() as u64;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            file.write_at(&buf, end)?;
            end += buf.len() as u64;
        }
        self.end = end;
        self.crc = crc;
        self.next_lsn = lsn;
        if !commit {
            self.pending.extend(written.iter().map(|f| (f.page, *f)));
            return Ok(Vec::new());
        }
        // Wszystkie ramki transakcji: wypchnięte wcześniej + właśnie zapisane.
        // (Strona może być w obu – liczy się ta z większym LSN, więc kolejność ma znaczenie.)
        let mut all: Vec<FrameRef> = self.pending.drain().map(|(_, f)| f).collect();
        all.append(&mut written);
        all.sort_unstable_by_key(|f| f.lsn);
        self.committed_end = self.end;
        self.committed_crc = self.crc;
        Ok(all)
    }

    /// Porzuca niezatwierdzone ramki; następny zapis je nadpisze.
    pub fn rollback(&mut self) {
        self.pending.clear();
        self.end = self.committed_end;
        self.crc = self.committed_crc;
    }

    /// Liczba zatwierdzonych ramek w pliku (miara rozmiaru WAL do decyzji o checkpoincie).
    pub fn committed_frames(&self) -> u64 {
        (self.committed_end - WAL_HDR) / self.frame_size() as u64
    }
}
