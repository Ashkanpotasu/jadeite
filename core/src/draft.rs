//! Brudnopis transakcji piszącej (0.13.0, krok 25d): lista jej zmian w B+drzewach, którą można odtworzyć na nowszym stanie bazy.
//!
//! Przy włączonym `concurrent_writes` transakcja trzyma pisarza tylko na czas jednej instrukcji. Między instrukcjami jej zmienione
//! strony leżą prywatnie w [`WriteView`](crate::pager::WriteView), a pisarz jest wolny. Gdy w tym czasie ktoś inny coś zatwierdził,
//! strony trzeba połączyć z nowym stanem: zwykle wystarczy zmienić stan bazowy (nikt nie ruszył tych samych stron), a gdy nie – strony
//! są porzucane i wszystkie zmiany z tej listy wykonywane jeszcze raz.
//!
//! Lista opisuje drzewa, nie wiersze SQL: obejmuje więc od razu indeksy, kaskady i skutki wyzwalaczy. Powtórzenie daje to samo, bo korzeń
//! drzewa tabeli i indeksu nigdy nie zmienia strony, a blokady wierszy i wartości ([`rowlock`](crate::rowlock)) nie pozwalają nikomu
//! innemu ruszyć tych samych kluczy. Czego nie da się tak opisać (schemat, `TRUNCATE`, HNSW, API klucz–wartość), wymaga pisarza na wyłączność.

use crate::btree::{BTree, Root};
use crate::error::{Error, Result};
use crate::page::PageId;
use crate::pager::PageWrite;

/// Największy dziennik; większa transakcja bierze pisarza na wyłączność (i tak zajęłaby dużo pamięci i długo się powtarzała).
const MAX_BYTES: usize = 16 << 20;

const DELETED: u32 = u32::MAX;
const GIN_ADD: u32 = u32::MAX - 1;
const GIN_DEL: u32 = u32::MAX - 2;

/// Zmiany jedna za drugą: `[korzeń u64][długość klucza u32][długość wartości u32][klucz][wartość]`.
/// Dla logicznych operacji GIN (format 32): `[korzeń u64][długość termu u32][GIN_ADD|GIN_DEL u32][długość klucza u32][term][klucz wiersza]`.
#[derive(Default)]
pub(crate) struct Log {
    bytes: Vec<u8>,
    count: usize,
}

/// Miejsce w dzienniku (koniec bajtów i liczba zmian).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Place {
    bytes: usize,
    count: usize,
}

impl Log {
    /// `false` = dziennik jest za duży; zmiany w nim nie ma.
    pub fn add(&mut self, root: PageId, key: &[u8], val: Option<&[u8]>) -> bool {
        let len = val.map_or(0, <[u8]>::len);
        if self.bytes.len() + key.len() + len > MAX_BYTES {
            return false;
        }
        self.bytes.extend_from_slice(&root.to_le_bytes());
        self.bytes.extend_from_slice(&(key.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(&val.map_or(DELETED, |v| v.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(key);
        self.bytes.extend_from_slice(val.unwrap_or_default());
        self.count += 1;
        true
    }

    /// Logiczna zmiana skompresowanej listy kluczy GIN; `false` = dziennik jest za duży.
    pub fn add_gin(&mut self, root: PageId, term: &[u8], row_key: &[u8], add: bool) -> bool {
        if self.bytes.len() + term.len() + row_key.len() > MAX_BYTES {
            return false;
        }
        self.bytes.extend_from_slice(&root.to_le_bytes());
        self.bytes.extend_from_slice(&(term.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(&(if add { GIN_ADD } else { GIN_DEL }).to_le_bytes());
        self.bytes.extend_from_slice(&(row_key.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(term);
        self.bytes.extend_from_slice(row_key);
        self.count += 1;
        true
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn place(&self) -> Place {
        Place { bytes: self.bytes.len(), count: self.count }
    }

    /// Porzuca zmiany po `place`.
    pub fn cut(&mut self, place: Place) {
        self.bytes.truncate(place.bytes);
        self.count = place.count;
    }

    /// Odwiedza wszystkie nie-GIN wpisy `(korzeń, klucz)` zapisane w dzienniku (dla `watch_root`).
    pub fn visit_keys(&self, mut f: impl FnMut(PageId, &[u8])) {
        let mut rest = self.bytes.as_slice();
        while !rest.is_empty() {
            let Some((head, tail)) = rest.split_first_chunk::<16>() else { return };
            let [r0, r1, r2, r3, r4, r5, r6, r7, k0, k1, k2, k3, v0, v1, v2, v3] = *head;
            let root = PageId::from_le_bytes([r0, r1, r2, r3, r4, r5, r6, r7]);
            let len = u32::from_le_bytes([v0, v1, v2, v3]);
            let key_len = u32::from_le_bytes([k0, k1, k2, k3]) as usize;
            if len == GIN_ADD || len == GIN_DEL {
                let Some((rk_head, tail)) = tail.split_first_chunk::<4>() else { return };
                let rk_len = u32::from_le_bytes(*rk_head) as usize;
                let Some(tail) = tail.get(key_len + rk_len..) else { return };
                rest = tail;
                continue;
            }
            let Some((key, tail)) = tail.split_at_checked(key_len) else { return };
            f(root, key);
            if len == DELETED {
                rest = tail;
            } else {
                let Some(tail) = tail.get(len as usize..) else { return };
                rest = tail;
            }
        }
    }

    /// Wykonuje zmiany od `from` do `to`. Zwraca ich liczbę.
    pub fn replay<P: PageWrite>(&self, from: Place, to: Place, pager: &mut P) -> Result<usize> {
        let mut rest = self.bytes.get(from.bytes..to.bytes).ok_or_else(broken)?;
        while !rest.is_empty() {
            let (head, tail) = rest.split_first_chunk::<16>().ok_or_else(broken)?;
            let [r0, r1, r2, r3, r4, r5, r6, r7, k0, k1, k2, k3, v0, v1, v2, v3] = *head;
            let root = PageId::from_le_bytes([r0, r1, r2, r3, r4, r5, r6, r7]);
            let len = u32::from_le_bytes([v0, v1, v2, v3]);
            let key_len = u32::from_le_bytes([k0, k1, k2, k3]) as usize;
            if len == GIN_ADD || len == GIN_DEL {
                let (rk_head, tail) = tail.split_first_chunk::<4>().ok_or_else(broken)?;
                let rk_len = u32::from_le_bytes(*rk_head) as usize;
                let (term, tail) = tail.split_at_checked(key_len).ok_or_else(broken)?;
                let (row_key, tail) = tail.split_at_checked(rk_len).ok_or_else(broken)?;
                if len == GIN_ADD {
                    crate::sql::gin::insert_posting_raw(&mut *pager, root, term, row_key)?;
                } else if !crate::sql::gin::delete_posting_raw(&mut *pager, root, term, row_key)? {
                    return Err(broken());
                }
                rest = tail;
                continue;
            }
            let (key, tail) = tail.split_at_checked(key_len).ok_or_else(broken)?;
            let mut tree = BTree::new(&mut *pager, Root::Fixed(root));
            if len == DELETED {
                if !tree.delete(key)? {
                    return Err(broken()); // wiersza nie mógł ruszyć nikt inny
                }
                rest = tail;
            } else {
                let (val, tail) = tail.split_at_checked(len as usize).ok_or_else(broken)?;
                tree.insert(key, val)?;
                rest = tail;
            }
        }
        Ok(to.count - from.count)
    }
}

fn broken() -> Error {
    Error::Corruption("the changes of this transaction no longer fit the database".into())
}
