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
//! ramka (40 B + strona): 0 numer strony u64 | 8 flagi u32 (1 = commit, 2 = punkt przywracania) | 12 suma u32
//!                  | 16 sól u64 | 24 numer commitu u64 | 32 czas commitu i64 (µs od 1970, UTC)
//!                  | 40 obraz strony (4096 B, zaszyfrowany 4136 B)
//! ```
//!
//! Numer i czas commitu (8e, WAL w wersji 2) są tylko w ramce z flagą commit (w pozostałych zera).
//! Numer rośnie o 1 z każdą transakcją i nie wraca do zera (zapisany też w nagłówku bazy), więc
//! zarchiwizowane ramki dają się ułożyć w ciąg i odtworzyć do wybranej transakcji albo chwili.
//! Ramka commitu z tym samym numerem co poprzednia to „odświeżenie” nagłówka bazy (checkpoint
//! zapisuje w ten sposób aktualny numer), a nie nowa transakcja. Punkt przywracania
//! (`pg_create_restore_point`) to osobny commit z jedną ramką: strona [`POINT_PAGE`] z nazwą.
//! WAL w wersji 1 (ramka 24 B, bez numeru i czasu) jest jeszcze odtwarzany po awarii; przy
//! pierwszym resecie plik dostaje wersję 2.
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
const VERSION: u32 = 2;
pub const WAL_HDR: u64 = 32;
/// Nagłówek ramki; za nim leży strona.
pub const FRAME_HDR: usize = 40;
/// Nagłówek ramki w WAL w wersji 1 (bez numeru i czasu commitu).
const FRAME_HDR_V1: usize = 24;
pub const FLAG_COMMIT: u32 = 1;
pub const FLAG_POINT: u32 = 2;
/// „Strona” ramki punktu przywracania (nie trafia do pliku bazy). `KEY_PAGE` to `u64::MAX`.
pub const POINT_PAGE: PageId = u64::MAX - 1;
/// Ile ramek zbieramy w pamięci przed jednym zapisem (1 MiB).
const BATCH: usize = 256;

/// Ramka zapisana w WAL: strona, offset obrazu strony w pliku, LSN.
#[derive(Debug, Clone, Copy)]
pub struct FrameRef {
    pub page: PageId,
    pub off: u64,
    pub lsn: u64,
}

/// Zapas miejsca w pliku na następne ramki. W testach mały: symulowany dysk kopiuje cały plik przy każdym fsync.
const RESERVE_MIN: u64 = if cfg!(test) { 32 << 10 } else { 4 << 20 };
const RESERVE_MAX: u64 = 32 << 20;

/// Stan niezatwierdzonej części WAL w chwili savepointu ([`WalWriter::mark`]).
#[derive(Debug, Clone)]
pub(crate) struct WalMark {
    end: u64,
    crc: u32,
    pending: PageMap<FrameRef>,
}

/// Numer i czas commitu (µs od 1970, UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Commit {
    pub number: u64,
    pub time: i64,
}

/// Wynik odtwarzania WAL przy otwarciu.
pub struct Recovered {
    /// Zatwierdzone strony (numer strony, offset obrazu strony) w kolejności zapisu.
    pub pages: Vec<(PageId, u64)>,
    /// Ostatni commit w pliku (tylko WAL w wersji 2).
    pub last: Option<Commit>,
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
    /// Długość pliku razem z miejscem zarezerwowanym na następne ramki ([`WalWriter::reserve`]).
    reserved: u64,
    /// LSN następnej ramki (rośnie zawsze, także po rollbacku i resecie).
    next_lsn: u64,
    /// Wersja pliku (1 tylko do pierwszego resetu po otwarciu starego WAL) i rozmiar nagłówka ramki.
    version: u32,
    frame_hdr: usize,
    /// Pierwszy i ostatni zatwierdzony commit w pliku (do archiwum); `first` = 0, gdy brak.
    first: Commit,
    last: Commit,
    /// Ostatni commit transakcji przed rollbackiem – tu wraca `last`.
    committed_last: Commit,
    /// Strony bieżącej transakcji wypchnięte z pamięci pisarza (jeszcze niezatwierdzone).
    pub pending: PageMap<FrameRef>,
}

pub(crate) fn seed(salt: u64) -> u32 {
    crc32c::crc32c(&salt.to_le_bytes())
}

/// Suma ramki: poprzednia suma + nagłówek ramki bez pola sumy + strona.
pub(crate) fn chain(prev: u32, frame: &[u8]) -> u32 {
    let c = crc32c::crc32c_append(prev, &frame[0..12]);
    crc32c::crc32c_append(c, &frame[16..])
}

/// Sól, rozmiar strony i wersja z poprawnego nagłówka albo `None`.
pub(crate) fn parse_header(h: &[u8]) -> Option<(u64, usize, u32)> {
    let page_len = get_u32(h, 12) as usize;
    let version = get_u32(h, 8);
    let ok = &h[0..8] == MAGIC
        && (1..=VERSION).contains(&version)
        && [PAGE_SIZE, SEALED_PAGE].contains(&page_len)
        && get_u32(h, 24) == crc32c::crc32c(&h[0..24]);
    ok.then(|| (get_u64(h, 16), page_len, version))
}

/// Tylko do odczytu wyszukuje najnowszą zatwierdzoną ramkę bloku klucza (`KEY_PAGE`) oraz rozmiar strony z nagłówka WAL.
pub(crate) fn scan_key_block(file: &dyn Storage) -> Result<(Option<PageBuf>, Option<usize>)> {
    let size = file.size()?;
    if size < WAL_HDR {
        return Ok((None, None));
    }
    let mut hdr = [0u8; WAL_HDR as usize];
    file.read_at(&mut hdr, 0)?;
    let Some((salt, page_len, version)) = parse_header(&hdr) else {
        return Ok((None, None));
    };
    let frame_hdr = if version == 1 { FRAME_HDR_V1 } else { FRAME_HDR };
    let frame_size = frame_hdr + page_len;
    let mut crc = seed(salt);
    let mut off = WAL_HDR;
    let mut frame = vec![0u8; frame_size];
    let mut tx_key: Option<PageBuf> = None;
    let mut committed_key: Option<PageBuf> = None;
    while off + frame_size as u64 <= size {
        file.read_at(&mut frame, off)?;
        if get_u64(&frame, 16) != salt {
            break;
        }
        let c = chain(crc, &frame);
        if c != get_u32(&frame, 12) {
            break;
        }
        let page = get_u64(&frame, 0);
        let flags = get_u32(&frame, 8);
        if page == crate::crypto::KEY_PAGE && page_len >= PAGE_SIZE {
            let mut key_buf = [0u8; PAGE_SIZE];
            key_buf.copy_from_slice(&frame[frame_hdr..frame_hdr + PAGE_SIZE]);
            if crate::crypto::is_key_block(&key_buf) {
                tx_key = Some(key_buf);
            }
        }
        crc = c;
        off += frame_size as u64;
        if flags & FLAG_COMMIT != 0
            && let Some(k) = tx_key.take()
        {
            committed_key = Some(k);
        }
    }
    Ok((committed_key, Some(page_len)))
}

/// Tylko do odczytu skanuje plik WAL dla narzędzia odzyskiwania (`recover`).
/// Zwraca mapę `PageId -> offset obrazu strony` dla wszystkich pełnych, zatwierdzonych transakcji
/// aż do pierwszego błędu oraz flagę `had_damage`, gdy nagłówek lub ramka przed czystym końcem były uszkodzone.
pub(crate) fn scan_committed(file: &dyn Storage, expected_page_len: usize) -> Result<(PageMap<u64>, bool)> {
    let size = file.size()?;
    let mut pages = PageMap::default();
    if size < WAL_HDR {
        return Ok((pages, size > 0));
    }
    let mut hdr = [0u8; WAL_HDR as usize];
    file.read_at(&mut hdr, 0)?;
    let Some((salt, page_len, version)) = parse_header(&hdr) else {
        return Ok((pages, true));
    };
    if page_len != expected_page_len {
        return Ok((pages, true));
    }
    let frame_hdr = if version == 1 { FRAME_HDR_V1 } else { FRAME_HDR };
    let frame_size = frame_hdr + page_len;
    let mut crc = seed(salt);
    let mut off = WAL_HDR;
    let mut frame = vec![0u8; frame_size];
    let mut tx: Vec<(PageId, u64)> = Vec::new();
    let mut had_damage = false;
    while off + frame_size as u64 <= size {
        file.read_at(&mut frame, off)?;
        if get_u64(&frame, 16) != salt {
            // Zarezerwowane miejsce na końcu WAL-a jest wypełnione zerami (sól nigdy nie jest zerem).
            if frame.iter().any(|&b| b != 0) {
                had_damage = true;
            }
            break;
        }
        let c = chain(crc, &frame);
        if c != get_u32(&frame, 12) {
            had_damage = true;
            break;
        }
        let page = get_u64(&frame, 0);
        let flags = get_u32(&frame, 8);
        if flags & FLAG_POINT == 0 && page != POINT_PAGE && page != crate::crypto::KEY_PAGE {
            tx.push((page, off + frame_hdr as u64));
        }
        crc = c;
        off += frame_size as u64;
        if flags & FLAG_COMMIT != 0 {
            for (p, p_off) in tx.drain(..) {
                pages.insert(p, p_off);
            }
        }
    }
    if !tx.is_empty() && off + frame_size as u64 > size && off < size {
        had_damage = true;
    }
    Ok((pages, had_damage))
}

/// Bieżący czas w µs od 1970 (UTC).
pub fn now_micros() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_micros()).unwrap_or(i64::MAX),
    }
}

impl WalWriter {
    /// Otwiera WAL. Zwraca stan pisarza i zatwierdzone ramki z pliku (w kolejności zapisu)
    /// – po awarii trzeba je skopiować do pliku bazy, zanim WAL zostanie wyczyszczony.
    pub fn open(file: &dyn Storage) -> Result<(WalWriter, Recovered)> {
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
            reserved: size,
            next_lsn: 1,
            version: found.map_or(VERSION, |f| f.2),
            frame_hdr: if found.is_some_and(|f| f.2 == 1) { FRAME_HDR_V1 } else { FRAME_HDR },
            first: Commit::default(),
            last: Commit::default(),
            committed_last: Commit::default(),
            pending: PageMap::default(),
        };
        let mut recovered = Recovered { pages: Vec::new(), last: None };
        match found {
            // Brak lub uszkodzony nagłówek: nagłówek zapisujemy tylko przy resecie, a reset jest
            // dopiero po pełnym checkpoincie – w takim WAL nie ma nic, czego brakuje w bazie.
            None => w.reset(file)?,
            Some(_) => {
                recovered.pages = w.recover(file, size)?;
                recovered.last = (w.version >= 2 && w.last.number != 0).then_some(w.last);
            }
        }
        Ok((w, recovered))
    }

    pub fn page_len(&self) -> usize {
        self.page_len
    }

    fn frame_size(&self) -> usize {
        self.frame_hdr + self.page_len
    }

    /// Ostatni zatwierdzony commit w pliku (numer 0 = żadnego).
    pub fn last_commit(&self) -> Commit {
        self.last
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
            let flags = get_u32(&frame, 8);
            if flags & FLAG_POINT == 0 {
                tx.push((get_u64(&frame, 0), off + self.frame_hdr as u64));
            }
            crc = c;
            off += frame.len() as u64;
            if flags & FLAG_COMMIT != 0 {
                committed.append(&mut tx);
                self.committed_end = off;
                self.committed_crc = crc;
                if self.version >= 2 {
                    let commit = Commit { number: get_u64(&frame, 24), time: get_u64(&frame, 32) as i64 };
                    if self.first.number == 0 {
                        self.first = commit;
                    }
                    self.last = commit;
                }
            }
        }
        self.end = self.committed_end;
        self.crc = self.committed_crc;
        self.committed_last = self.last;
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
        self.version = VERSION;
        self.frame_hdr = FRAME_HDR;
        self.first = Commit::default();
        self.last = Commit::default();
        self.committed_last = Commit::default();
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
        self.reserved = WAL_HDR;
        self.crc = seed(self.salt);
        self.committed_crc = self.crc;
        Ok(())
    }

    /// Wydłuża plik z zapasem, gdy `frames` następnych ramek się w nim nie zmieści. Dopisywanie na końcu pliku czeka na trwający
    /// fsync tego pliku (macOS), a zapis w istniejące miejsce nie, więc bez zapasu commity szłyby po jednym na fsync. Zapas to zera,
    /// a sól nigdy nie jest zerem, więc odtwarzanie kończy na nim tak samo jak na końcu pliku. Znika przy [`WalWriter::reset`].
    pub fn reserve(&mut self, file: &dyn Storage, frames: usize) {
        let need = self.end + (frames * self.frame_size()) as u64;
        if need > self.reserved && !file.in_memory() {
            let len = need + (need / 4).clamp(RESERVE_MIN, RESERVE_MAX);
            // to tylko przyspieszenie: bez zapasu zapis sam wydłuży plik, a prawdziwy błąd dysku zgłosi on
            if file.set_len(len).is_ok() {
                self.reserved = len;
            }
        }
    }

    /// Dopisuje ramki stron. Przy `commit` ostatnia ramka dostaje znacznik commitu z numerem i czasem,
    /// a wynik to wszystkie ramki transakcji (wcześniej wypchnięte + nowe) w kolejności LSN. Bez `commit`
    /// ramki trafiają do `pending`. Strony muszą być zapieczętowane. Ramka strony [`POINT_PAGE`] dostaje
    /// flagę punktu przywracania.
    pub fn append(
        &mut self,
        file: &dyn Storage,
        layout: &Layout,
        pages: &[(PageId, &PageBuf)],
        commit: Option<Commit>,
    ) -> Result<Vec<FrameRef>> {
        debug_assert_eq!(self.version, VERSION, "WAL is reset to the current version on open");
        let size = self.frame_size();
        let mut buf = Vec::with_capacity(pages.len().min(BATCH) * size);
        let (mut end, mut crc, mut lsn) = (self.end, self.crc, self.next_lsn);
        let mut written = Vec::with_capacity(pages.len());
        for (i, &(id, page)) in pages.iter().enumerate() {
            let at = buf.len();
            buf.resize(at + size, 0);
            let frame = &mut buf[at..];
            put_u64(frame, 0, id);
            let mut flags = if id == POINT_PAGE { FLAG_POINT } else { 0 };
            if let Some(c) = commit
                && i + 1 == pages.len()
            {
                flags |= FLAG_COMMIT;
                put_u64(frame, 24, c.number);
                put_u64(frame, 32, c.time as u64);
            }
            put_u32(frame, 8, flags);
            put_u64(frame, 16, self.salt);
            layout.encode(id, page, &mut frame[FRAME_HDR..])?;
            crc = chain(crc, frame);
            put_u32(frame, 12, crc);
            if id != POINT_PAGE {
                written.push(FrameRef { page: id, off: end + (at + FRAME_HDR) as u64, lsn });
            }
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
        let Some(c) = commit else {
            self.pending.extend(written.iter().map(|f| (f.page, *f)));
            return Ok(Vec::new());
        };
        // Wszystkie ramki transakcji: wypchnięte wcześniej + właśnie zapisane.
        // (Strona może być w obu – liczy się ta z większym LSN, więc kolejność ma znaczenie.)
        let mut all: Vec<FrameRef> = self.pending.drain().map(|(_, f)| f).collect();
        all.append(&mut written);
        all.sort_unstable_by_key(|f| f.lsn);
        self.committed_end = self.end;
        self.committed_crc = self.crc;
        if self.first.number == 0 {
            self.first = c;
        }
        self.last = c;
        self.committed_last = c;
        Ok(all)
    }

    /// LSN, który dostanie następna ramka.
    pub fn next_lsn(&self) -> u64 {
        self.next_lsn
    }

    /// Miejsce w niezatwierdzonej części WAL (savepoint): koniec, suma łańcuchowa i wypchnięte strony.
    pub fn mark(&self) -> WalMark {
        WalMark { end: self.end, crc: self.crc, pending: self.pending.clone() }
    }

    /// Wraca do `mark` (ROLLBACK TO SAVEPOINT): ramki dopisane później zostaną nadpisane, jak przy rollbacku.
    /// LSN nie wraca – rośnie zawsze.
    pub fn rewind(&mut self, mark: &WalMark) {
        debug_assert!(mark.end >= self.committed_end && mark.end <= self.end);
        self.end = mark.end;
        self.crc = mark.crc;
        self.pending = mark.pending.clone();
    }

    /// Porzuca niezatwierdzone ramki; następny zapis je nadpisze.
    pub fn rollback(&mut self) {
        self.pending.clear();
        self.end = self.committed_end;
        self.crc = self.committed_crc;
        self.last = self.committed_last;
    }

    /// Liczba zatwierdzonych ramek w pliku (miara rozmiaru WAL do decyzji o checkpoincie).
    pub fn committed_frames(&self) -> u64 {
        (self.committed_end - WAL_HDR) / self.frame_size() as u64
    }

    /// Kopiuje zatwierdzone ramki do archiwum (`dir`) jako segment `<linia>-<pierwszy>-<ostatni>.jdtwal`:
    /// najpierw `…-partial`, fsync, zmiana nazwy, fsync katalogu. WAL w wersji 1 (bez numerów) i WAL bez
    /// commitów nie dają segmentu. Wołane przed resetem, gdy wszystko jest już w pliku bazy.
    pub fn archive(&self, file: &dyn Storage, dir: &std::path::Path, lineage: u64) -> std::io::Result<()> {
        if self.version < 2 || self.first.number == 0 {
            return Ok(());
        }
        let len = self.committed_end - WAL_HDR;
        let mut h = [0u8; SEGMENT_HDR];
        h[0..8].copy_from_slice(SEGMENT_MAGIC);
        put_u32(&mut h, 8, SEGMENT_VERSION);
        put_u32(&mut h, 12, self.page_len as u32);
        put_u64(&mut h, 16, lineage);
        put_u64(&mut h, 24, self.first.number);
        put_u64(&mut h, 32, self.last.number);
        put_u64(&mut h, 40, self.salt);
        put_u64(&mut h, 48, len);
        let c = crc32c::crc32c(&h[0..56]);
        put_u32(&mut h, 56, c);
        let name = segment_name(lineage, self.first.number, self.last.number);
        let path = dir.join(&name);
        let partial = dir.join(format!("{name}-partial"));
        let out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&partial)?;
        let result = (|| {
            use std::io::Write;
            let mut w = std::io::BufWriter::with_capacity(1 << 20, &out);
            w.write_all(&h)?;
            let mut chunk = vec![0u8; (1 << 20).min(len as usize)];
            let mut off = 0;
            while off < len {
                let n = chunk.len().min((len - off) as usize);
                file.read_at(&mut chunk[..n], WAL_HDR + off).map_err(std::io::Error::other)?;
                w.write_all(&chunk[..n])?;
                off += n as u64;
            }
            w.flush()?;
            drop(w);
            out.sync_all()?;
            std::fs::rename(&partial, &path)?;
            crate::storage::sync_parent_dir(&path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        result
    }
}

// ---------------------------------------------------------------- segmenty archiwum (8e)

/// Segment archiwum: nagłówek (64 B) i ramki WAL w wersji 2 skopiowane bez zmian (od bajtu 32 WAL-a).
/// ```text
/// 0 magic "JDTARCH\0" | 8 wersja u32 | 12 rozmiar strony na dysku u32 | 16 linia bazy u64
/// | 24 pierwszy commit u64 | 32 ostatni commit u64 | 40 sól WAL-a u64 | 48 długość ramek u64
/// | 56 CRC32C bajtów 0..56 u32 | 60 zarezerwowane
/// ```
pub const SEGMENT_HDR: usize = 64;
const SEGMENT_MAGIC: &[u8; 8] = b"JDTARCH\0";
const SEGMENT_VERSION: u32 = 1;
pub const SEGMENT_EXT: &str = "jdtwal";

pub fn segment_name(lineage: u64, first: u64, last: u64) -> String {
    format!("{lineage:016x}-{first:020}-{last:020}.{SEGMENT_EXT}")
}

/// Nagłówek segmentu archiwum.
#[derive(Debug, Clone, Copy)]
pub struct Segment {
    pub page_len: usize,
    pub lineage: u64,
    pub first: u64,
    pub last: u64,
    pub salt: u64,
    pub len: u64,
}

impl Segment {
    pub fn parse(h: &[u8]) -> Option<Segment> {
        if h.len() < SEGMENT_HDR || &h[0..8] != SEGMENT_MAGIC || get_u32(h, 8) != SEGMENT_VERSION {
            return None;
        }
        if get_u32(h, 56) != crc32c::crc32c(&h[0..56]) {
            return None;
        }
        let page_len = get_u32(h, 12) as usize;
        let s = Segment {
            page_len,
            lineage: get_u64(h, 16),
            first: get_u64(h, 24),
            last: get_u64(h, 32),
            salt: get_u64(h, 40),
            len: get_u64(h, 48),
        };
        let size = (FRAME_HDR + page_len) as u64;
        let ok = [PAGE_SIZE, SEALED_PAGE].contains(&page_len) && s.first != 0 && s.first <= s.last && s.len.is_multiple_of(size) && s.len > 0;
        ok.then_some(s)
    }

    pub fn frame_size(&self) -> usize {
        FRAME_HDR + self.page_len
    }
}

/// Czytnik ramek segmentu: sprawdza sumę łańcuchową każdej ramki.
pub struct SegmentFrames {
    crc: u32,
    salt: u64,
}

/// Ramka segmentu po sprawdzeniu sumy.
pub struct Frame<'a> {
    pub page: PageId,
    pub flags: u32,
    pub commit: Commit,
    /// Obraz strony w postaci dyskowej.
    pub raw: &'a [u8],
}

impl SegmentFrames {
    pub fn new(salt: u64) -> SegmentFrames {
        SegmentFrames { crc: seed(salt), salt }
    }

    /// Sprawdza kolejną ramkę (cały bufor `frame`); `None` = zła suma albo sól (uszkodzony segment).
    pub fn next<'a>(&mut self, frame: &'a [u8]) -> Option<Frame<'a>> {
        if frame.len() <= FRAME_HDR || get_u64(frame, 16) != self.salt {
            return None;
        }
        let c = chain(self.crc, frame);
        if c != get_u32(frame, 12) {
            return None;
        }
        self.crc = c;
        Some(Frame {
            page: get_u64(frame, 0),
            flags: get_u32(frame, 8),
            commit: Commit { number: get_u64(frame, 24), time: get_u64(frame, 32) as i64 },
            raw: &frame[FRAME_HDR..],
        })
    }
}
