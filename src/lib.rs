//! # Jadeite
//!
//! Wbudowana, plikowa baza danych klucz–wartość oparta na B+drzewie, z transakcjami ACID
//! i dziennikiem WAL. Rdzeń przyszłego silnika SQL.
//!
//! ```no_run
//! use jadeite::Db;
//!
//! let mut db = Db::open("app.jdt")?;
//!
//! // autocommit: każde wywołanie to osobna, trwała transakcja
//! db.put(b"user:1", b"Ala")?;
//!
//! // jawna transakcja: wszystko albo nic
//! let mut tx = db.begin();
//! tx.put(b"konto:1", b"90")?;
//! tx.put(b"konto:2", b"110")?;
//! tx.commit()?; // bez commit (np. przy błędzie i `?`) transakcja jest wycofywana
//!
//! for item in db.prefix(b"user:") {
//!     let (k, v) = item?;
//!     println!("{:?} = {:?}", k, v);
//! }
//! db.close()?;
//! # Ok::<(), jadeite::Error>(())
//! ```
//!
//! Obok pliku bazy powstaje plik `<nazwa>-wal` (np. `app.jdt-wal`) – dziennik zatwierdzonych
//! transakcji, które nie trafiły jeszcze do pliku bazy. Nie usuwaj go ręcznie, gdy baza jest
//! zamknięta po awarii: przy otwarciu zostanie z niego odtworzona.

mod btree;
mod error;
mod overflow;
mod page;
mod pager;
mod storage;
mod wal;

#[cfg(test)]
mod crash_tests;

use std::ops::Bound;
use std::path::{Path, PathBuf};

pub use btree::{Iter, MAX_KEY_SIZE, MAX_VALUE_SIZE, TreeStats};
pub use error::{Error, Result};
pub use page::PAGE_SIZE;

use btree::BTree;
use pager::Pager;
use storage::{FileStorage, Storage};

/// Kiedy commit czeka na fizyczny zapis na nośnik (fsync).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// fsync przy każdym commicie: zatwierdzona transakcja przetrwa nawet utratę zasilania.
    /// Najbezpieczniejszy i domyślny; na macOS to ok. 250 commitów/s (jeden commit może
    /// jednak zawierać tysiące operacji).
    #[default]
    Full,
    /// fsync tylko przy checkpoincie: po utracie zasilania mogą zniknąć ostatnie commity,
    /// ale baza **nigdy nie jest uszkodzona**. Wielokrotnie szybszy przy małych transakcjach.
    Normal,
}

/// Opcje otwarcia bazy.
#[derive(Debug, Clone)]
pub struct Options {
    /// Rozmiar cache w stronach (po 4 KiB). Domyślnie 4096 stron = 16 MiB.
    pub cache_pages: usize,
    /// Tryb trwałości commitów. Domyślnie [`SyncMode::Full`].
    pub sync: SyncMode,
}

impl Default for Options {
    fn default() -> Self {
        Options { cache_pages: 4096, sync: SyncMode::Full }
    }
}

/// Ścieżka pliku WAL: `<plik bazy>-wal`.
fn wal_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push("-wal");
    PathBuf::from(p)
}

/// Otwarta baza danych. Plik jest blokowany na wyłączność do zamknięcia.
pub struct Db {
    tree: BTree,
}

impl Db {
    /// Otwiera bazę, tworząc plik, jeśli nie istnieje. Jeśli po awarii został plik WAL,
    /// zatwierdzone w nim transakcje są odtwarzane.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        Self::open_with(path, Options::default())
    }

    pub fn open_with(path: impl AsRef<Path>, options: Options) -> Result<Db> {
        let path = path.as_ref();
        let db = FileStorage::open(path, true)?; // najpierw blokada, potem WAL
        let wal = FileStorage::open(&wal_path(path), false)?;
        Self::open_storage(Box::new(db), Box::new(wal), options)
    }

    pub(crate) fn open_storage(db: Box<dyn Storage>, wal: Box<dyn Storage>, options: Options) -> Result<Db> {
        let pager = Pager::open(db, wal, options.cache_pages, options.sync)?;
        Ok(Db { tree: BTree::new(pager) })
    }

    /// Rozpoczyna transakcję. Do jej zakończenia baza jest pożyczona przez transakcję
    /// (kompilator pilnuje, żeby naraz była tylko jedna).
    pub fn begin(&mut self) -> Transaction<'_> {
        Transaction { db: self, active: true }
    }

    /// Wstawia lub nadpisuje wartość (autocommit).
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        self.autocommit(|t| t.insert(key, value))
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.tree.get(key)
    }

    /// Usuwa klucz (autocommit). Zwraca `true`, jeśli istniał.
    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        self.autocommit(|t| t.delete(key))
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

    /// Kopiuje zatwierdzone transakcje z WAL do pliku bazy i czyści WAL. Dzieje się to
    /// też samo (gdy WAL urośnie do ~4 MiB) i przy zamknięciu. W trybie [`SyncMode::Normal`]
    /// to także punkt trwałości: po powrocie wszystkie commity są na dysku.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.tree.pager.checkpoint()
    }

    /// Zamyka bazę (z checkpointem), zwracając ewentualny błąd zapisu
    /// (zwykłe `drop` robi to samo, ale błąd ignoruje).
    pub fn close(mut self) -> Result<()> {
        self.checkpoint()
    }

    /// Sprawdza całą strukturę pliku. Odpowiednik `PRAGMA integrity_check` z SQLite.
    pub fn check_integrity(&mut self) -> Result<TreeStats> {
        self.tree.check()
    }

    fn autocommit<T>(&mut self, op: impl FnOnce(&mut BTree) -> Result<T>) -> Result<T> {
        let result = op(&mut self.tree).and_then(|v| self.tree.pager.commit().map(|()| v));
        if result.is_err() {
            self.tree.pager.rollback();
        }
        result
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.tree.pager.rollback(); // gdyby została niezakończona transakcja (np. mem::forget)
        let _ = self.tree.pager.checkpoint();
    }
}

/// Transakcja: zmiany są widoczne w niej od razu, a dla innych i na dysku dopiero po
/// [`commit`](Transaction::commit) – wszystkie naraz albo żadna.
///
/// Odpowiednik JDBC z `setAutoCommit(false)`. Porzucenie bez `commit` (koniec zasięgu,
/// błąd z `?`) wycofuje transakcję – jak try-with-resources, które woła `rollback()`.
///
/// Błędy walidacji (`KeyTooLarge`, `ValueTooLarge`) nie przerywają transakcji. Błąd zapisu
/// lub uszkodzenie danych wycofuje ją od razu; kolejne operacje zwracają
/// [`Error::TransactionAborted`].
pub struct Transaction<'db> {
    db: &'db mut Db,
    active: bool,
}

impl Transaction<'_> {
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        self.run(|t| t.insert(key, value))
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.run(|t| t.get(key))
    }

    /// Usuwa klucz. Zwraca `true`, jeśli istniał.
    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        self.run(|t| t.delete(key))
    }

    /// Iteruje po kluczach w zakresie (widzi zmiany tej transakcji).
    pub fn range(&mut self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        self.db.range(start, end)
    }

    pub fn iter(&mut self) -> Iter<'_> {
        self.db.iter()
    }

    pub fn prefix(&mut self, prefix: &[u8]) -> Iter<'_> {
        self.db.prefix(prefix)
    }

    /// Zatwierdza transakcję. Po powrocie (w trybie [`SyncMode::Full`]) zmiany są trwałe.
    /// Przy błędzie transakcja jest wycofana.
    pub fn commit(mut self) -> Result<()> {
        if !self.active {
            return Err(Error::TransactionAborted);
        }
        self.active = false;
        let pager = &mut self.db.tree.pager;
        let result = pager.commit();
        if result.is_err() {
            pager.rollback();
        }
        result
    }

    /// Wycofuje transakcję (to samo robi porzucenie jej bez `commit`).
    pub fn rollback(mut self) {
        self.abort();
    }

    fn abort(&mut self) {
        if self.active {
            self.active = false;
            self.db.tree.pager.rollback();
        }
    }

    fn run<T>(&mut self, op: impl FnOnce(&mut BTree) -> Result<T>) -> Result<T> {
        if !self.active {
            return Err(Error::TransactionAborted);
        }
        let result = op(&mut self.db.tree);
        if let Err(Error::Io(_) | Error::Corruption(_)) = &result {
            // Drzewo mogło zostać zmienione do połowy – jedyny bezpieczny stan to ostatni commit.
            self.abort();
        }
        result
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        self.abort();
    }
}
