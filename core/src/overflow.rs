//! Strony przepełnienia (overflow): łańcuch stron na wartości, które nie mieszczą się w liściu.
//!
//! Liść trzyma wtedy tylko odwołanie: długość całej wartości i numer pierwszej strony.
//! Każda strona łańcucha:
//!
//! ```text
//! 0  CRC32C | 4 typ=Overflow | 6 bajty danych na tej stronie u16 | 8 LSN u64 (zarezerwowane)
//! 16 następna strona u64 (0 = koniec łańcucha)
//! 24 dane (do OVERFLOW_CAP bajtów)
//! ```
//!
//! Wszystkie strony poza ostatnią są pełne, więc długość z liścia jednoznacznie wyznacza,
//! ile bajtów musi mieć każda strona. Odczyt sprawdza to na każdym kroku: uszkodzony
//! łańcuch (zły typ, zła długość, cykl, zbyt długi łańcuch) daje `Error::Corruption`.

use crate::error::{Error, Result};
use crate::page::*;
use crate::pager::{PageRead, PageWrite};

const OFF_USED: usize = 6;
const OFF_NEXT: usize = 16;
const OFF_DATA: usize = 24;
/// Bajty danych na jednej stronie przepełnienia.
pub const OVERFLOW_CAP: usize = PAGE_SIZE - OFF_DATA;

/// Wspólne źródło bajtów dla strumieniowego dekodera kompresji ([`crate::compress::StreamDecoder`]).
#[allow(dead_code)]
pub(crate) trait ChunkRead {
    fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize>;
}

impl ChunkRead for &[u8] {
    fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize> {
        let n = self.len().min(dst.len());
        dst[..n].copy_from_slice(&self[..n]);
        *self = &self[n..];
        Ok(n)
    }
}

/// Strumieniowy czytnik łańcucha przepełnienia – trzyma w pamięci tylko jedną stronę (4 KiB).
#[allow(dead_code)]
pub struct Reader<'a, P: PageRead + ?Sized> {
    pager: &'a mut P,
    next: PageId,
    remaining: usize,
    buf: [u8; PAGE_SIZE],
    pos: usize,
    end: usize,
    total: usize,
}

#[allow(dead_code)]
impl<'a, P: PageRead + ?Sized> Reader<'a, P> {
    pub fn new(pager: &'a mut P, first: PageId, len: u32) -> Result<Self> {
        let total = checked_len(pager, first, len)?;
        Ok(Reader {
            pager,
            next: first,
            remaining: total,
            buf: [0u8; PAGE_SIZE],
            pos: 0,
            end: 0,
            total,
        })
    }

    pub fn len(&self) -> usize {
        self.total
    }

    pub fn remaining(&self) -> usize {
        (self.end - self.pos) + self.remaining
    }

    fn fill(&mut self) -> Result<bool> {
        if self.pos < self.end {
            return Ok(true);
        }
        if self.remaining == 0 {
            return Ok(false);
        }
        let id = self.next;
        self.pager.read_uncached(id, &mut self.buf)?;
        let corrupt = |what: &str| Error::Corruption(format!("overflow page {id}: {what}"));
        if self.buf[OFF_TYPE] != PageType::Overflow as u8 {
            return Err(corrupt("not an overflow page"));
        }
        let used = get_u16(&self.buf, OFF_USED) as usize;
        if used != self.remaining.min(OVERFLOW_CAP) {
            return Err(corrupt("length does not match the value length"));
        }
        let next = get_u64(&self.buf, OFF_NEXT);
        if self.remaining == used && next != 0 {
            return Err(corrupt("chain longer than the value"));
        }
        self.remaining -= used;
        self.next = next;
        self.pos = OFF_DATA;
        self.end = OFF_DATA + used;
        Ok(true)
    }

    pub fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() || !self.fill()? {
            return Ok(0);
        }
        let n = (self.end - self.pos).min(dst.len());
        dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    pub fn skip(&mut self, mut n: usize) -> Result<usize> {
        let mut skipped = 0;
        while n > 0 && self.fill()? {
            let take = (self.end - self.pos).min(n);
            self.pos += take;
            skipped += take;
            n -= take;
        }
        Ok(skipped)
    }
}

impl<P: PageRead + ?Sized> ChunkRead for Reader<'_, P> {
    fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize> {
        Reader::read_chunk(self, dst)
    }
}

impl<P: PageRead + ?Sized> std::io::Read for Reader<'_, P> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.read_chunk(buf).map_err(|e| match e {
            Error::Io(io) => io,
            other => std::io::Error::other(other.to_string()),
        })
    }
}

/// Strumieniowy pisarz łańcucha przepełnienia – przydziela i zapisuje kolejne strony w miarę napływu danych.
#[allow(dead_code)]
pub struct Writer<'a, P: PageWrite + ?Sized> {
    pager: &'a mut P,
    first: Option<PageId>,
    cur: Option<PageId>,
    buf: [u8; OVERFLOW_CAP],
    used: usize,
    total: usize,
}

#[allow(dead_code)]
impl<'a, P: PageWrite + ?Sized> Writer<'a, P> {
    pub fn new(pager: &'a mut P) -> Self {
        Writer { pager, first: None, cur: None, buf: [0u8; OVERFLOW_CAP], used: 0, total: 0 }
    }

    fn flush_page(&mut self, next: PageId) -> Result<PageId> {
        let id = match self.cur {
            Some(id) => id,
            None => {
                let id = self.pager.allocate()?;
                self.first = Some(id);
                id
            }
        };
        let page = self.pager.overwrite(id)?;
        page.fill(0);
        page[OFF_TYPE] = PageType::Overflow as u8;
        put_u16(page, OFF_USED, self.used as u16);
        put_u64(page, OFF_NEXT, next);
        page[OFF_DATA..OFF_DATA + self.used].copy_from_slice(&self.buf[..self.used]);
        self.used = 0;
        Ok(id)
    }

    pub fn write_all(&mut self, mut data: &[u8]) -> Result<()> {
        let new_total = self.total.saturating_add(data.len());
        if new_total > crate::MAX_VALUE_SIZE {
            return Err(Error::ValueTooLarge { len: new_total, max: crate::MAX_VALUE_SIZE });
        }
        while !data.is_empty() {
            if self.used == OVERFLOW_CAP {
                let next = self.pager.allocate()?;
                self.flush_page(next)?;
                self.cur = Some(next);
            }
            if self.cur.is_none() {
                let id = self.pager.allocate()?;
                self.first = Some(id);
                self.cur = Some(id);
            }
            let space = OVERFLOW_CAP - self.used;
            let take = space.min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            self.total += take;
            data = &data[take..];
        }
        Ok(())
    }

    /// Zamyka łańcuch i zwraca `(pierwsza strona, długość)`. Wymaga zapisania co najmniej 1 bajtu.
    pub fn finish(mut self) -> Result<(PageId, u32)> {
        debug_assert!(self.total > 0);
        let last = self.flush_page(0)?;
        Ok((self.first.unwrap_or(last), self.total as u32))
    }
}

/// Zapisuje wartość w nowym łańcuchu stron. Zwraca numer pierwszej strony.
pub fn write<P: PageWrite + ?Sized>(pager: &mut P, data: &[u8]) -> Result<PageId> {
    debug_assert!(!data.is_empty());
    let mut chunks = data.chunks(OVERFLOW_CAP).peekable();
    let first = pager.allocate()?;
    let mut cur = first;
    while let Some(chunk) = chunks.next() {
        // następną stronę przydzielamy przed zapisem bieżącej, żeby od razu wpisać do niej wskaźnik
        let next = if chunks.peek().is_some() { pager.allocate()? } else { 0 };
        let buf = pager.overwrite(cur)?;
        buf.fill(0);
        buf[OFF_TYPE] = PageType::Overflow as u8;
        put_u16(buf, OFF_USED, chunk.len() as u16);
        put_u64(buf, OFF_NEXT, next);
        buf[OFF_DATA..OFF_DATA + chunk.len()].copy_from_slice(chunk);
        cur = next;
    }
    Ok(first)
}

/// Odczytuje całą wartość z łańcucha.
pub fn read<P: PageRead + ?Sized>(pager: &mut P, first: PageId, len: u32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(checked_len(pager, first, len)?);
    walk(pager, first, len, |_, data| out.extend_from_slice(data))?;
    Ok(out)
}

/// Numery wszystkich stron łańcucha (po sprawdzeniu jego poprawności).
pub fn pages<P: PageRead + ?Sized>(pager: &mut P, first: PageId, len: u32) -> Result<Vec<PageId>> {
    let mut ids = Vec::with_capacity(checked_len(pager, first, len)?.div_ceil(OVERFLOW_CAP));
    walk(pager, first, len, |id, _| ids.push(id))?;
    Ok(ids)
}

/// Zwalnia cały łańcuch (strony są zerowane przez `Pager::free`).
pub fn free<P: PageWrite + ?Sized>(pager: &mut P, first: PageId, len: u32) -> Result<()> {
    for id in pages(pager, first, len)? {
        pager.free(id)?;
    }
    Ok(())
}

/// Przepisuje wskaźniki `next` w skopiowanym już łańcuchu przepełnienia według mapy `remap`.
pub(crate) fn remap_chain<P: PageWrite + ?Sized>(
    pager: &mut P,
    first: PageId,
    remap: &std::collections::HashMap<PageId, PageId>,
) -> Result<()> {
    let mut cur = first;
    let mut seen = 0u64;
    while cur != 0 {
        seen += 1;
        if seen > pager.header().page_count {
            return Err(Error::Corruption(format!("overflow page {cur}: cycle in chain")));
        }
        let next = {
            let buf = pager.read(cur)?;
            if buf[OFF_TYPE] != PageType::Overflow as u8 {
                return Err(Error::Corruption(format!("overflow page {cur}: not an overflow page")));
            }
            get_u64(buf, OFF_NEXT)
        };
        let dest_next = if next == 0 { 0 } else { remap.get(&next).copied().unwrap_or(next) };
        if dest_next != next {
            put_u64(pager.write(cur)?, OFF_NEXT, dest_next);
        }
        cur = dest_next;
    }
    Ok(())
}

/// Sprawdza, czy długość z liścia jest wiarygodna, zanim cokolwiek zaalokujemy:
/// uszkodzona długość nie może wymusić alokacji większej niż sam plik.
fn checked_len<P: PageRead + ?Sized>(pager: &P, first: PageId, len: u32) -> Result<usize> {
    let len = len as usize;
    let pages = len.div_ceil(OVERFLOW_CAP) as u64;
    if len == 0 || len > crate::MAX_VALUE_SIZE || pages >= pager.header().page_count {
        return Err(Error::Corruption(format!("overflow chain at page {first}: invalid length {len}")));
    }
    Ok(len)
}

/// Przechodzi łańcuch i woła `f(id, dane_strony)`. Każda strona musi mieć dokładnie
/// `min(pozostało, OVERFLOW_CAP)` bajtów – to też gwarantuje zakończenie przy cyklu.
fn walk<P: PageRead + ?Sized>(pager: &mut P, first: PageId, len: u32, mut f: impl FnMut(PageId, &[u8])) -> Result<()> {
    let mut remaining = checked_len(pager, first, len)?;
    let mut id = first;
    let mut buf = [0u8; PAGE_SIZE];
    loop {
        pager.read_uncached(id, &mut buf)?;
        let corrupt = |what: &str| Error::Corruption(format!("overflow page {id}: {what}"));
        if buf[OFF_TYPE] != PageType::Overflow as u8 {
            return Err(corrupt("not an overflow page"));
        }
        let used = get_u16(&buf, OFF_USED) as usize;
        if used != remaining.min(OVERFLOW_CAP) {
            return Err(corrupt("length does not match the value length"));
        }
        f(id, &buf[OFF_DATA..OFF_DATA + used]);
        remaining -= used;
        let next = get_u64(&buf, OFF_NEXT);
        if remaining == 0 {
            if next != 0 {
                return Err(corrupt("chain longer than the value"));
            }
            return Ok(());
        }
        id = next;
    }
}

/// Odczytuje łańcuch przepełnienia przez podaną funkcję `read_page` (używane przez `recover`).
/// Alokuje pamięć przyrostowo i chroni przed cyklami oraz zawyżoną długością.
pub(crate) fn read_tolerant(
    first: PageId,
    len: u32,
    read_page: &mut impl FnMut(PageId, &mut PageBuf) -> Result<()>,
) -> Result<Vec<u8>> {
    let total = len as usize;
    if total == 0 || total > crate::btree::MAX_VALUE_SIZE || first == 0 {
        return Err(Error::Corruption("corrupted overflow reference".into()));
    }
    let mut out = Vec::with_capacity(total.min(65_536));
    let mut seen = std::collections::HashSet::new();
    let mut id = first;
    let mut remaining = total;
    let mut buf = [0u8; PAGE_SIZE];
    while remaining > 0 {
        if id == 0 || !seen.insert(id) {
            return Err(Error::Corruption(format!("corrupted overflow chain at page {id}")));
        }
        read_page(id, &mut buf)?;
        if buf[OFF_TYPE] != PageType::Overflow as u8 {
            return Err(Error::Corruption(format!("page {id} is not an overflow page")));
        }
        let used = get_u16(&buf, OFF_USED) as usize;
        let expected = remaining.min(OVERFLOW_CAP);
        if used != expected {
            return Err(Error::Corruption(format!("overflow page {id} length mismatch")));
        }
        let next = get_u64(&buf, OFF_NEXT);
        out.extend_from_slice(&buf[OFF_DATA..OFF_DATA + used]);
        remaining -= used;
        if (remaining == 0) != (next == 0) {
            return Err(Error::Corruption(format!("overflow chain end mismatch at page {id}")));
        }
        id = next;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SyncMode;
    use crate::pager::Pager;
    use crate::storage::sim::SimDisk;

    fn new_pager() -> Pager {
        let disk = SimDisk::new(2);
        Pager::open(disk.file(0), disk.file(1), &crate::Options { cache_pages: 16, sync: SyncMode::Normal, ..Default::default() }).unwrap()
    }

    /// Zapisuje w transakcji `p` łańcuch 3 stron (2 pełne + 100 B). Zwraca (pierwsza strona, długość).
    fn setup<P: PageWrite>(p: &mut P) -> (PageId, u32) {
        let data: Vec<u8> = (0..2 * OVERFLOW_CAP + 100).map(|i| i as u8).collect();
        let first = write(p, &data).unwrap();
        assert_eq!(read(p, first, data.len() as u32).unwrap(), data);
        (first, data.len() as u32)
    }

    fn assert_corrupt(r: Result<Vec<u8>>) {
        assert!(matches!(r, Err(Error::Corruption(_))), "expected corruption, got {r:?}");
    }

    #[test]
    fn corrupted_chains_are_detected() {
        // zły typ strony w środku łańcucha
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let (first, len) = setup(&mut p);
        let second = get_u64(p.read(first).unwrap(), OFF_NEXT);
        p.write(second).unwrap()[OFF_TYPE] = PageType::Leaf as u8;
        assert_corrupt(read(&mut p, first, len));

        // zła liczba bajtów na stronie
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let (first, len) = setup(&mut p);
        put_u16(p.write(first).unwrap(), OFF_USED, 10);
        assert_corrupt(read(&mut p, first, len));

        // cykl: druga strona wskazuje z powrotem na pierwszą
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let (first, len) = setup(&mut p);
        let second = get_u64(p.read(first).unwrap(), OFF_NEXT);
        put_u64(p.write(second).unwrap(), OFF_NEXT, first);
        assert_corrupt(read(&mut p, first, len));

        // łańcuch dłuższy niż wartość (ostatnia strona ma następnika)
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let (first, len) = setup(&mut p);
        let second = get_u64(p.read(first).unwrap(), OFF_NEXT);
        let third = get_u64(p.read(second).unwrap(), OFF_NEXT);
        put_u64(p.write(third).unwrap(), OFF_NEXT, first);
        assert_corrupt(read(&mut p, first, len));

        // długości z liścia nie zgadzają się z łańcuchem albo są absurdalne
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let (first, len) = setup(&mut p);
        assert_corrupt(read(&mut p, first, len - 1));
        assert_corrupt(read(&mut p, first, len + 1));
        assert_corrupt(read(&mut p, first, 0));
        assert_corrupt(read(&mut p, first, u32::MAX));
        assert_corrupt(read(&mut p, 0, len));
        assert!(matches!(free(&mut p, first, len + 1), Err(Error::Corruption(_))));
        assert_eq!(read(&mut p, first, len).unwrap().len(), len as usize); // nic nie zostało zwolnione
    }

    #[test]
    fn streaming_writer_and_reader_match_bulk() {
        let pager = new_pager();
        let mut p = pager.begin().unwrap();
        let data: Vec<u8> = (0..3 * OVERFLOW_CAP + 777).map(|i| (i * 31 + 7) as u8).collect();
        let mut w = Writer::new(&mut p);
        for chunk in data.chunks(500) {
            w.write_all(chunk).unwrap();
        }
        let (first, len) = w.finish().unwrap();
        assert_eq!(len as usize, data.len());
        assert_eq!(read(&mut p, first, len).unwrap(), data);

        let mut r = Reader::new(&mut p, first, len).unwrap();
        assert_eq!(r.len(), data.len());
        let mut out = Vec::new();
        let mut buf = [0u8; 333];
        loop {
            let n = r.read_chunk(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(r.remaining(), 0);
        assert_eq!(out, data);

        // `skip` przez granice stron
        let mut r = Reader::new(&mut p, first, len).unwrap();
        let skip_n = OVERFLOW_CAP + 123;
        assert_eq!(r.skip(skip_n).unwrap(), skip_n);
        let mut tail = Vec::new();
        std::io::Read::read_to_end(&mut r, &mut tail).unwrap();
        assert_eq!(tail, data[skip_n..]);

        // wykrywanie uszkodzenia ostatniej strony w strumieniu
        let second = get_u64(p.read(first).unwrap(), OFF_NEXT);
        p.write(second).unwrap()[OFF_TYPE] = PageType::Leaf as u8;
        let mut r = Reader::new(&mut p, first, len).unwrap();
        let mut tmp = vec![0u8; data.len()];
        assert!(matches!(r.read_chunk(&mut tmp), Err(Error::Corruption(_)) | Ok(_)));
        let err = (0..10).find_map(|_| r.read_chunk(&mut tmp).err());
        assert!(matches!(err, Some(Error::Corruption(_))));
    }
}
