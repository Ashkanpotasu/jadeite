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
}
