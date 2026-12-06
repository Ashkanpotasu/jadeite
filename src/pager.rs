//! Pager: plik podzielony na strony + buffer pool (cache stron w RAM).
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
//! 48      8        licznik zmian (rośnie przy każdym flush)
//! ```
//!
//! Cache używa algorytmu CLOCK (przybliżenie LRU o stałym koszcie).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::page::*;

const MAGIC: &[u8; 8] = b"JADEITE\0";
const FORMAT_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub page_count: u64,
    pub freelist_head: PageId,
    pub root: PageId,
    pub change_counter: u64,
}

impl Header {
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
        Ok(Header {
            page_count: get_u64(buf, 24),
            freelist_head: get_u64(buf, 32),
            root: get_u64(buf, 40),
            change_counter: get_u64(buf, 48),
        })
    }
}

/// Szybki hasz dla numerów stron (mnożenie Fibonacciego zamiast SipHash).
#[derive(Default)]
struct PageIdHasher(u64);

impl Hasher for PageIdHasher {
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

type PageTable = HashMap<PageId, usize, BuildHasherDefault<PageIdHasher>>;

struct Frame {
    id: Option<PageId>,
    data: Box<PageBuf>,
    dirty: bool,
    referenced: bool,
}

pub struct Pager {
    file: File,
    frames: Vec<Frame>,
    table: PageTable,
    hand: usize,
    header: Header,
    header_dirty: bool,
}

impl Pager {
    pub fn open(path: &Path, cache_pages: usize) -> Result<Pager> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;

        // Wyłączna blokada: dwie instancje piszące do jednego pliku = pewne uszkodzenie.
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Locked),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }

        let len = file.metadata()?.len();
        let header = if len == 0 {
            let h = Header { page_count: 1, freelist_head: 0, root: 0, change_counter: 0 };
            let mut buf = Box::new([0u8; PAGE_SIZE]);
            h.encode(&mut buf);
            write_at(&file, &buf[..], 0)?;
            file.sync_all()?;
            h
        } else {
            if len < PAGE_SIZE as u64 {
                return Err(Error::Corruption("file too short to be a database".into()));
            }
            let mut buf = Box::new([0u8; PAGE_SIZE]);
            read_at(&file, &mut buf[..], 0)?;
            let h = Header::decode(&buf)?;
            if h.page_count == 0 || h.page_count.saturating_mul(PAGE_SIZE as u64) > len {
                return Err(Error::Corruption(format!(
                    "header claims {} pages but file has {} bytes",
                    h.page_count, len
                )));
            }
            h
        };

        let n = cache_pages.max(8);
        let frames = (0..n)
            .map(|_| Frame {
                id: None,
                data: Box::new([0u8; PAGE_SIZE]),
                dirty: false,
                referenced: false,
            })
            .collect();

        Ok(Pager {
            file,
            frames,
            table: PageTable::with_capacity_and_hasher(n, Default::default()),
            hand: 0,
            header,
            header_dirty: false,
        })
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
        let f = &mut self.frames[i];
        f.dirty = true;
        Ok(&mut f.data)
    }

    /// Strona do całkowitego nadpisania: jeśli nie ma jej w cache, nie jest czytana z dysku.
    pub fn overwrite(&mut self, id: PageId) -> Result<&mut PageBuf> {
        self.check_id(id)?;
        let i = self.frame_for(id, false)?;
        let f = &mut self.frames[i];
        f.dirty = true;
        Ok(&mut f.data)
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

    /// Zapisuje wszystkie zmienione strony, potem nagłówek; po każdym etapie fsync.
    pub fn flush(&mut self) -> Result<()> {
        let mut dirty: Vec<usize> =
            (0..self.frames.len()).filter(|&i| self.frames[i].dirty).collect();
        if dirty.is_empty() && !self.header_dirty {
            return Ok(());
        }
        // Zapis w kolejności numerów stron = bardziej sekwencyjne I/O.
        dirty.sort_by_key(|&i| self.frames[i].id);
        for i in dirty {
            let f = &mut self.frames[i];
            let id = f.id.expect("dirty frame without page id");
            seal(&mut f.data, id);
            write_at(&self.file, &f.data[..], id * PAGE_SIZE as u64)?;
            f.dirty = false;
        }
        self.file.sync_data()?;

        self.header.change_counter += 1;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        self.header.encode(&mut buf);
        write_at(&self.file, &buf[..], 0)?;
        self.file.sync_data()?;
        self.header_dirty = false;
        Ok(())
    }

    fn frame_for(&mut self, id: PageId, load: bool) -> Result<usize> {
        if let Some(&i) = self.table.get(&id) {
            self.frames[i].referenced = true;
            return Ok(i);
        }
        let i = self.victim()?;
        let f = &mut self.frames[i];
        if load {
            read_at(&self.file, &mut f.data[..], id * PAGE_SIZE as u64)?;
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
        Ok(i)
    }

    /// CLOCK: wskazówka obiega ramki; ramka z ustawionym bitem „referenced” dostaje
    /// drugą szansę, pierwsza bez niego jest wyrzucana (z zapisem, jeśli brudna).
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
                write_at(&self.file, &f.data[..], id * PAGE_SIZE as u64)?;
                f.dirty = false;
            }
            self.table.remove(&id);
            f.id = None;
            return Ok(i);
        }
    }
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, off)
}

#[cfg(unix)]
fn write_at(file: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, off)
}

#[cfg(windows)]
fn read_at(file: &File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn write_at(file: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}
