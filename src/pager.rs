//! Pager: plik podzielony na strony + buffer pool (cache stron w RAM) + transakcje przez WAL.
//!
//! Strona 0 to nagłówek pliku:
//!
//! ```text
//! offset  rozmiar  pole
//! 0       4        CRC32C
//! 4       1        typ = Header
//! 8       8        magic "JADEITE\0"
//! 16      4        wersja formatu
//! 20      4        rozmiar strony
//! 24      8        liczba stron w pliku
//! 32      8        głowa listy wolnych stron (0 = brak)
//! 40      8        korzeń B+drzewa (0 = puste drzewo)
//! 48      8        licznik zmian (rośnie przy każdym commicie, który zmienia nagłówek)
//! ```
//!
//! **Transakcje.** Każda zmiana strony w cache to część bieżącej transakcji (ramka „brudna”).
//! `commit` dopisuje brudne strony (i nagłówek, jeśli się zmienił) do WAL; `rollback` po prostu
//! wyrzuca brudne ramki z cache i przywraca nagłówek z ostatniego commitu. Plik bazy zmienia
//! się tylko w `checkpoint`. Gdy transakcja nie mieści się w cache, nadmiarowe strony trafiają
//! do WAL jako niezatwierdzone ramki (bez znacznika commitu – po awarii są ignorowane).
//!
//! Cache używa algorytmu CLOCK (przybliżenie LRU o stałym koszcie).

use std::collections::HashSet;
use std::io;

use crate::SyncMode;
use crate::error::{Error, Result};
use crate::page::*;
use crate::storage::Storage;
use crate::wal::Wal;

const MAGIC: &[u8; 8] = b"JADEITE\0";
const FORMAT_VERSION: u32 = 3;
/// Checkpoint, gdy w WAL jest tyle zatwierdzonych ramek (~4 MiB).
const CHECKPOINT_FRAMES: u64 = 1000;

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub page_count: u64,
    pub freelist_head: PageId,
    pub root: PageId,
    pub change_counter: u64,
}

impl Header {
    fn new() -> Header {
        Header { page_count: 1, freelist_head: 0, root: 0, change_counter: 0 }
    }

    fn encode(&self, buf: &mut PageBuf) {
        buf.fill(0);
        buf[OFF_TYPE] = PageType::Header as u8;
        buf[8..16].copy_from_slice(MAGIC);
        put_u32(buf, 16, FORMAT_VERSION);
        put_u32(buf, 20, PAGE_SIZE as u32);
        put_u64(buf, 24, self.page_count);
        put_u64(buf, 32, self.freelist_head);
        put_u64(buf, 40, self.root);
        put_u64(buf, 48, self.change_counter);
        seal(buf, 0);
    }

    fn decode(buf: &PageBuf) -> Result<Header> {
        if &buf[8..16] != MAGIC {
            return Err(Error::Corruption("not a Jadeite database file".into()));
        }
        if !verify(buf, 0) {
            return Err(Error::Corruption("header checksum mismatch".into()));
        }
        let version = get_u32(buf, 16);
        if version != FORMAT_VERSION {
            return Err(Error::Corruption(format!("unsupported format version {version}")));
        }
        let page_size = get_u32(buf, 20) as usize;
        if page_size != PAGE_SIZE {
            return Err(Error::Corruption(format!("unsupported page size {page_size}")));
        }
        let h = Header {
            page_count: get_u64(buf, 24),
            freelist_head: get_u64(buf, 32),
            root: get_u64(buf, 40),
            change_counter: get_u64(buf, 48),
        };
        if h.page_count == 0 {
            return Err(Error::Corruption("header claims zero pages".into()));
        }
        Ok(h)
    }
}

struct Frame {
    id: Option<PageId>,
    data: Box<PageBuf>,
    /// Zmieniona w bieżącej (niezatwierdzonej) transakcji.
    dirty: bool,
    referenced: bool,
}

pub struct Pager {
    db: Box<dyn Storage>,
    wal: Wal,
    sync: SyncMode,
    frames: Vec<Frame>,
    table: PageMap<usize>,
    /// Ramki oznaczone jako brudne w bieżącej transakcji (mogą się powtarzać).
    dirty_list: Vec<usize>,
    hand: usize,
    /// Nagłówek bieżącej transakcji.
    header: Header,
    /// Nagłówek z ostatniego commitu.
    committed: Header,
    header_dirty: bool,
    /// Ustawiane po błędzie zapisu w commit/checkpoint: stan pliku jest wtedy niepewny
    /// (np. fsync zawiódł), więc dalsze zapisy są odrzucane do ponownego otwarcia bazy.
    poisoned: bool,
}

impl Pager {
    /// Otwiera bazę: odtwarza zatwierdzone transakcje z WAL i od razu robi checkpoint.
    pub fn open(mut db: Box<dyn Storage>, wal: Box<dyn Storage>, cache_pages: usize, sync: SyncMode) -> Result<Pager> {
        let mut wal = Wal::open(wal)?;
        let db_len = db.size()?;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        let fresh = if let Some((off, _)) = wal.lookup(0) {
            wal.read_page(off, &mut buf)?;
            false
        } else if db_len == 0 {
            true // nowa baza (albo awaria przed pierwszym commitem – też nic w niej nie ma)
        } else if db_len < PAGE_SIZE as u64 {
            return Err(Error::Corruption("file too short to be a database".into()));
        } else {
            db.read_at(&mut buf[..], 0)?;
            false
        };
        let header = if fresh { Header::new() } else { Header::decode(&buf)? };

        let n = cache_pages.max(8);
        let frames = (0..n)
            .map(|_| Frame { id: None, data: Box::new([0u8; PAGE_SIZE]), dirty: false, referenced: false })
            .collect();
        let mut pager = Pager {
            db,
            wal,
            sync,
            frames,
            table: PageMap::with_capacity_and_hasher(n, Default::default()),
            dirty_list: Vec::new(),
            hand: 0,
            header,
            committed: header,
            header_dirty: fresh,
            poisoned: false,
        };
        if fresh {
            pager.commit()?; // nagłówek nowej bazy też idzie przez WAL – utworzenie jest atomowe
        }
        pager.checkpoint()?;

        let len = pager.db.size()?;
        if pager.header.page_count.saturating_mul(PAGE_SIZE as u64) > len {
            return Err(Error::Corruption(format!(
                "header claims {} pages but file has {} bytes",
                pager.header.page_count, len
            )));
        }
        Ok(pager)
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn set_root(&mut self, root: PageId) {
        self.header.root = root;
        self.header_dirty = true;
    }

    fn check_id(&self, id: PageId) -> Result<()> {
        if id == 0 || id >= self.header.page_count {
            return Err(Error::Corruption(format!(
                "page reference {id} out of range (page count {})",
                self.header.page_count
            )));
        }
        Ok(())
    }

    fn check_poisoned(&self) -> Result<()> {
        if self.poisoned {
            return Err(Error::Io(io::Error::other(
                "database is unusable after an earlier write failure; reopen it",
            )));
        }
        Ok(())
    }

    fn mark_dirty(&mut self, i: usize) {
        if !self.frames[i].dirty {
            self.frames[i].dirty = true;
            self.dirty_list.push(i);
        }
    }

    /// Strona do odczytu.
    pub fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        self.check_id(id)?;
        let i = self.frame_for(id, true)?;
        Ok(&self.frames[i].data)
    }

    /// Strona do zmiany w miejscu: wczytana (jeśli trzeba) i oznaczona jako brudna.
    pub fn write(&mut self, id: PageId) -> Result<&mut PageBuf> {
        self.check_id(id)?;
        let i = self.frame_for(id, true)?;
        self.mark_dirty(i);
        Ok(&mut self.frames[i].data)
    }

    /// Strona do całkowitego nadpisania: jeśli nie ma jej w cache, nie jest czytana z dysku.
    pub fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf> {
        self.check_id(id)?;
        let i = self.frame_for(id, false)?;
        self.mark_dirty(i);
        Ok(&mut self.frames[i].data)
    }

    /// Przydziela stronę: najpierw z listy wolnych, w ostateczności rozszerza plik.
    pub fn allocate(&mut self) -> Result<PageId> {
        let id = if self.header.freelist_head != 0 {
            let id = self.header.freelist_head;
            let buf = self.read(id)?;
            if buf[OFF_TYPE] != PageType::FreeList as u8 {
                return Err(Error::Corruption(format!("page {id} on free list is not free")));
            }
            self.header.freelist_head = get_u64(buf, 8);
            id
        } else {
            let id = self.header.page_count;
            self.header.page_count += 1;
            id
        };
        self.header_dirty = true;
        self.overwrite(id)?.fill(0);
        Ok(id)
    }

    /// Oddaje stronę na listę wolnych. Zawartość jest zerowana, żeby usunięte dane
    /// nie zostawały w pliku.
    pub fn free(&mut self, id: PageId) -> Result<()> {
        let head = self.header.freelist_head;
        let buf = self.overwrite(id)?;
        buf.fill(0);
        buf[OFF_TYPE] = PageType::FreeList as u8;
        put_u64(buf, 8, head);
        self.header.freelist_head = id;
        self.header_dirty = true;
        Ok(())
    }

    /// Wszystkie strony z listy wolnych (do sprawdzania integralności).
    pub fn freelist_pages(&mut self) -> Result<Vec<PageId>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut id = self.header.freelist_head;
        while id != 0 {
            if !seen.insert(id) {
                return Err(Error::Corruption(format!("cycle in free list at page {id}")));
            }
            let buf = self.read(id)?;
            if buf[OFF_TYPE] != PageType::FreeList as u8 {
                return Err(Error::Corruption(format!("page {id} on free list is not free")));
            }
            out.push(id);
            id = get_u64(buf, 8);
        }
        Ok(out)
    }

    /// Zatwierdza bieżącą transakcję: brudne strony (+ nagłówek) do WAL, w trybie `Full` fsync.
    /// Po błędzie wołający musi zrobić `rollback`.
    pub fn commit(&mut self) -> Result<()> {
        self.check_poisoned()?;
        let mut dirty = std::mem::take(&mut self.dirty_list);
        dirty.retain(|&i| self.frames[i].dirty);
        dirty.sort_unstable_by_key(|&i| self.frames[i].id);
        dirty.dedup();
        if dirty.is_empty() && !self.header_dirty && !self.wal.has_pending() {
            return Ok(()); // transakcja tylko czytała
        }
        for &i in &dirty {
            let f = &mut self.frames[i];
            seal(&mut f.data, f.id.expect("dirty frame without page id"));
        }
        // Znacznik commitu musi być na jakiejś ramce: gdy nie ma brudnych stron (wszystko
        // zostało wcześniej wypchnięte do WAL), commit niesie ramka nagłówka.
        let with_header = self.header_dirty || dirty.is_empty();
        let mut header_buf = Box::new([0u8; PAGE_SIZE]);
        let mut header = self.header;
        if with_header {
            header.change_counter += 1;
            header.encode(&mut header_buf);
        }
        let mut pages: Vec<(PageId, &PageBuf)> =
            dirty.iter().map(|&i| (self.frames[i].id.unwrap(), &*self.frames[i].data)).collect();
        if with_header {
            pages.push((0, &header_buf));
        }
        let written = self.wal.append(&pages, true);
        let result = match (written, self.sync) {
            (Ok(()), SyncMode::Full) => self.wal.sync(),
            (r, _) => r,
        };
        if let Err(e) = result {
            // Nie wiemy, co dotarło na dysk – nie ryzykujemy dalszych zapisów.
            self.poisoned = true;
            self.dirty_list = dirty;
            return Err(e);
        }
        self.wal.mark_committed();
        for &i in &dirty {
            self.frames[i].dirty = false;
        }
        self.header = header;
        self.committed = header;
        self.header_dirty = false;
        if self.wal.committed_frames() >= CHECKPOINT_FRAMES {
            self.checkpoint()?;
        }
        Ok(())
    }

    /// Wycofuje bieżącą transakcję: brudne ramki znikają z cache, nagłówek wraca do stanu
    /// z ostatniego commitu, niezatwierdzone ramki w WAL zostaną nadpisane.
    pub fn rollback(&mut self) {
        for f in &mut self.frames {
            if f.dirty {
                if let Some(id) = f.id.take() {
                    self.table.remove(&id);
                }
                f.dirty = false;
                f.referenced = false;
            }
        }
        self.dirty_list.clear();
        self.wal.rollback();
        self.header = self.committed;
        self.header_dirty = false;
    }

    /// Kopiuje zatwierdzone strony z WAL do pliku bazy i czyści WAL.
    /// Wolno wołać tylko poza transakcją (bez brudnych stron).
    pub fn checkpoint(&mut self) -> Result<()> {
        self.check_poisoned()?;
        debug_assert!(self.frames.iter().all(|f| !f.dirty), "checkpoint inside a transaction");
        if self.wal.committed_frames() == 0 {
            return Ok(());
        }
        let result = self.checkpoint_inner();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn checkpoint_inner(&mut self) -> Result<()> {
        // Najpierw WAL musi być trwały (w trybie Normal commit nie robił fsync): po awarii
        // w trakcie kopiowania plik bazy jest częściowo nowy i tylko WAL pozwala to dokończyć.
        self.wal.sync()?;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        for (id, off) in self.wal.committed_pages() {
            // Czysta ramka w cache = dokładnie zatwierdzona wersja; oszczędzamy odczyt z WAL.
            let data: &PageBuf = match self.table.get(&id) {
                Some(&i) => &self.frames[i].data,
                None => {
                    self.wal.read_page(off, &mut buf)?;
                    &buf
                }
            };
            self.db.write_at(&data[..], id * PAGE_SIZE as u64)?;
        }
        self.db.sync()?;
        self.wal.reset()
    }

    fn frame_for(&mut self, id: PageId, load: bool) -> Result<usize> {
        if let Some(&i) = self.table.get(&id) {
            self.frames[i].referenced = true;
            return Ok(i);
        }
        let i = self.victim()?;
        let f = &mut self.frames[i];
        let mut uncommitted = false;
        if load {
            match self.wal.lookup(id) {
                Some((off, pending)) => {
                    self.wal.read_page(off, &mut f.data)?;
                    uncommitted = pending;
                }
                None => self.db.read_at(&mut f.data[..], id * PAGE_SIZE as u64)?,
            }
            if !verify(&f.data, id) {
                return Err(Error::Corruption(format!("checksum mismatch on page {id}")));
            }
        } else {
            f.data.fill(0);
        }
        f.id = Some(id);
        f.dirty = false;
        f.referenced = true;
        self.table.insert(id, i);
        if uncommitted {
            // Wersja z tej samej, jeszcze otwartej transakcji: przy rollbacku musi zniknąć.
            self.mark_dirty(i);
        }
        Ok(i)
    }

    /// CLOCK: wskazówka obiega ramki; ramka z ustawionym bitem „referenced” dostaje
    /// drugą szansę, pierwsza bez niego jest wyrzucana. Brudna (niezatwierdzona) strona
    /// trafia przy tym do WAL jako ramka bez znacznika commitu.
    fn victim(&mut self) -> Result<usize> {
        loop {
            let i = self.hand;
            self.hand = (self.hand + 1) % self.frames.len();
            let f = &mut self.frames[i];
            let Some(id) = f.id else { return Ok(i) };
            if f.referenced {
                f.referenced = false;
                continue;
            }
            if f.dirty {
                seal(&mut f.data, id);
                self.wal.append(&[(id, &f.data)], false)?;
                f.dirty = false;
            }
            self.table.remove(&id);
            f.id = None;
            return Ok(i);
        }
    }
}
