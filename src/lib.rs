//! # Jadeite
//!
//! Wbudowana, plikowa baza danych klucz–wartość oparta na B+drzewie.
//! Rdzeń przyszłego silnika SQL (faza 1–2 z planu).
//!
//! ```no_run
//! use jadeite::Db;
//!
//! let mut db = Db::open("app.jdt")?;
//! db.put(b"user:1", b"Ala")?;
//! assert_eq!(db.get(b"user:1")?, Some(b"Ala".to_vec()));
//! for item in db.prefix(b"user:") {
//!     let (k, v) = item?;
//!     println!("{:?} = {:?}", k, v);
//! }
//! db.flush()?; // punkt trwałości: po powrocie dane są na dysku
//! # Ok::<(), jadeite::Error>(())
//! ```
//!
//! **Uwaga (faza 2):** brak jeszcze WAL, więc awaria *w trakcie* `flush()` może uszkodzić
//! plik (zostanie to wykryte przez sumy kontrolne, ale nie naprawione). Atomowe
//! transakcje i odtwarzanie po awarii dodaje faza 3.

mod btree;
mod error;
mod overflow;
mod page;
mod pager;

use std::ops::Bound;
use std::path::Path;

pub use btree::{Iter, TreeStats, MAX_KEY_SIZE, MAX_VALUE_SIZE};
pub use error::{Error, Result};
pub use page::PAGE_SIZE;

use btree::BTree;
use pager::Pager;

/// Opcje otwarcia bazy.
#[derive(Debug, Clone)]
pub struct Options {
    /// Rozmiar cache w stronach (po 4 KiB). Domyślnie 4096 stron = 16 MiB.
    pub cache_pages: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options { cache_pages: 4096 }
    }
}

/// Otwarta baza danych. Plik jest blokowany na wyłączność do zamknięcia.
pub struct Db {
    tree: BTree,
}

impl Db {
    /// Otwiera bazę, tworząc plik, jeśli nie istnieje.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        Self::open_with(path, Options::default())
    }

    pub fn open_with(path: impl AsRef<Path>, options: Options) -> Result<Db> {
        let pager = Pager::open(path.as_ref(), options.cache_pages)?;
        Ok(Db { tree: BTree::new(pager) })
    }

    /// Wstawia lub nadpisuje wartość.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        self.tree.insert(key, value)
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.tree.get(key)
    }

    /// Usuwa klucz. Zwraca `true`, jeśli istniał.
    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        self.tree.delete(key)
    }

    /// Iteruje po kluczach w zakresie, rosnąco.
    pub fn range(&mut self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        self.tree.range(start, end)
    }

    /// Iteruje po wszystkich kluczach, rosnąco.
    pub fn iter(&mut self) -> Iter<'_> {
        self.tree.range(Bound::Unbounded, Bound::Unbounded)
    }

    /// Iteruje po kluczach zaczynających się od `prefix`.
    pub fn prefix(&mut self, prefix: &[u8]) -> Iter<'_> {
        let end = btree::prefix_end(prefix);
        let mut it = self.tree.range(Bound::Included(prefix), Bound::Unbounded);
        it.set_end(end);
        it
    }

    /// Zapisuje wszystkie zmiany na dysk (z fsync).
    pub fn flush(&mut self) -> Result<()> {
        self.tree.pager.flush()
    }

    /// Zamyka bazę, zwracając ewentualny błąd zapisu
    /// (zwykłe `drop` też zapisuje, ale błąd ignoruje).
    pub fn close(mut self) -> Result<()> {
        self.flush()
    }

    /// Sprawdza całą strukturę pliku. Odpowiednik `PRAGMA integrity_check` z SQLite.
    pub fn check_integrity(&mut self) -> Result<TreeStats> {
        self.tree.check()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.tree.pager.flush();
    }
}
