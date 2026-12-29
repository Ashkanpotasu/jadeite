//! # Jadeite
//!
//! Wbudowana, plikowa baza danych: SQL w dialekcie PostgreSQL ([`Db::execute`], [`Db::query`])
//! i proste API klucz–wartość, na B+drzewach z transakcjami ACID, WAL i MVCC.
//!
//! ```no_run
//! use std::sync::Arc;
//! use jadeite::Db;
//!
//! let db = Arc::new(Db::open("app.jdt")?); // Db można współdzielić między wątkami
//!
//! // autocommit: każde wywołanie to osobna, trwała transakcja
//! db.put(b"user:1", b"Ala")?;
//!
//! // transakcja pisząca: wszystko albo nic; naraz jedna (inne czekają do busy_timeout)
//! let mut tx = db.begin()?;
//! tx.put(b"konto:1", b"90")?;
//! tx.put(b"konto:2", b"110")?;
//! tx.commit()?; // bez commit (np. przy błędzie i `?`) transakcja jest wycofywana
//!
//! // transakcja czytająca: spójny snapshot, dowolnie wiele naraz, nigdy nie czeka
//! let r = db.read();
//! for item in r.prefix(b"user:") {
//!     let (k, v) = item?;
//!     println!("{:?} = {:?}", k, v);
//! }
//! # Ok::<(), jadeite::Error>(())
//! ```
//!
//! Obok pliku bazy powstaje plik `<nazwa>-wal` (np. `app.jdt-wal`) – dziennik zatwierdzonych
//! transakcji, które nie trafiły jeszcze do pliku bazy. Nie usuwaj go ręcznie, gdy baza jest
//! zamknięta po awarii: przy otwarciu zostanie z niego odtworzona.

mod advisory;
mod notify;
mod backup;
mod blob;
mod btree;
mod cache;
mod compress;
mod crypto;
mod draft;
mod error;
mod interrupt;
mod overflow;
mod page;
mod pager;
mod restore;
mod rowlock;
mod script;
mod session;
mod sql;
mod stack;
mod storage;
mod sync;
mod wal;

#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
mod sched_tests;
#[cfg(test)]
mod panic_tests;

use crate::sync::Mutex;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use crate::sync::Arc;
use std::time::Duration;

pub use btree::{Iter, MAX_KEY_SIZE, MAX_VALUE_SIZE, TreeStats};
pub use crypto::Password;
pub use restore::{RestoreOptions, Restored, Until, prune_archive, restore};
pub use error::{Error, Result, SqlError};
pub use page::PAGE_SIZE;
pub use script::{ImportOptions, Imported, Skipped};
#[doc(hidden)]
pub use blob::BlobBuffer;
#[doc(hidden)]
pub use script::Loader;
pub use notify::Notification;
pub use session::Session;
#[doc(hidden)]
pub use session::refuse_login;
#[doc(hidden)]
pub use interrupt::{Interrupt, check_interrupt};
#[doc(hidden)]
pub use sql::{Description, Notice, Mailbox, Open, Prepared, RowsEnums, RowsZone, Settled, SessionHandle, SettingsMark, catalog_scope, collect_notices, parse_jsonpath, value_offset};
pub use sql::{
    Array, ArrayType, BitString, Circle, ColumnInfo, DataType, Dimension, GeoKind, Geometry, HalfVec, Inet, IndexInfo, IndexMethod, IndexPart, Interval, IntervalFields, Json, Jsonb, KeyOpt, Line, Mac, Money, Multirange, Numeric, Point, Range, RangeKind, Record, Rect,
    Reg, RegKind, Row, RowLock, Rows, SavepointCommand, SparseVec, StatementInfo, TimeTz, TsQuery, TsVector, Value, Vector, Xml,
};

use btree::{BTree, Root, Source};
use pager::{Pager, Snapshot, WriteView};
use session::{Scope, ScopeMark};
use rowlock::Keep;
use sql::{Deferred, Settings};
use storage::{FileStorage, MemStorage, Storage};

/// Kiedy commit czeka na fizyczny zapis na nośnik (fsync).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// fsync przy każdym commicie: zatwierdzona transakcja przetrwa nawet utratę zasilania.
    /// Najbezpieczniejszy i domyślny. Commity wielu wątków naraz dzielą jeden fsync
    /// (group commit); pojedynczy wątek na macOS to ok. 250 commitów/s.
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
    /// Tyle samo stron może zmienić transakcja, zanim nadmiar trafi do WAL.
    pub cache_pages: usize,
    /// Tryb trwałości commitów. Domyślnie [`SyncMode::Full`].
    pub sync: SyncMode,
    /// Jak długo [`Db::begin`] czeka, gdy pisze inna transakcja. Domyślnie 10 s.
    pub busy_timeout: Duration,
    /// Hasło. Nowa baza z hasłem jest szyfrowana (plik i WAL); istniejąca zaszyfrowana bez
    /// niego się nie otworzy. Zgubionego hasła nie da się odzyskać. Otwarcie trwa wtedy
    /// dłużej (ok. 0,1 s) i na chwilę zajmuje 64 MiB – to celowa przeszkoda dla zgadujących.
    ///
    /// ```no_run
    /// use jadeite::{Db, Options};
    /// let db = Db::open_with("app.jdt", Options { password: Some("tajne".into()), ..Options::default() })?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub password: Option<Password>,
    /// Kompresja wartości większych niż ok. 1 KB (LZ4), gdy faktycznie zmniejsza zajęte
    /// miejsce. Domyślnie włączona; wyłączenie dotyczy tylko nowych zapisów.
    pub compression: bool,
    /// Katalog archiwum WAL do odtwarzania do chwili (PITR, [`restore`]). Przed każdym czyszczeniem
    /// WAL-a (checkpoint) jego zatwierdzone transakcje trafiają tam jako plik segmentu `*.jdtwal`.
    /// Katalog musi już istnieć, inaczej baza się nie otworzy (literówka w ścieżce nie może wyłączyć archiwum po cichu).
    /// Gdy zapis do archiwum się nie uda, WAL nie jest czyszczony (rośnie do udanej próby), a błąd
    /// zgłasza [`Db::checkpoint`]. Domyślnie brak archiwum.
    pub wal_archive: Option<PathBuf>,
    /// Kilku piszących naraz: transakcja z [`Session::begin_concurrent`] trzyma pisarza tylko na czas jednej instrukcji i zatwierdzenia,
    /// a poza tym blokuje pojedyncze wiersze, jak w PostgreSQL. Przydaje się, gdy transakcje między zapisami liczą albo na coś czekają.
    /// Domyślnie wyłączone: pisze jedna transakcja naraz.
    pub concurrent_writes: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            cache_pages: 4096,
            sync: SyncMode::Full,
            busy_timeout: Duration::from_secs(10),
            password: None,
            compression: true,
            wal_archive: None,
            concurrent_writes: false,
        }
    }
}

/// Szyfrowanie kopii zapasowej ([`BackupOptions::encryption`]).
#[derive(Debug, Clone, Default)]
pub enum Encryption {
    /// Jak w bazie źródłowej: kopia zaszyfrowanej bazy ma ten sam klucz danych i to samo hasło.
    #[default]
    Same,
    /// Kopia bez szyfrowania (odszyfrowanie bazy).
    None,
    /// Kopia zaszyfrowana nowym, losowym kluczem danych chronionym tym hasłem: zaszyfrowanie
    /// zwykłej bazy albo wymiana klucza (stare kopie i stare hasło nic o nowej nie zdradzą).
    Password(Password),
}

/// Opcje kopii zapasowej ([`Db::backup_with`]).
#[derive(Debug, Clone, Default)]
pub struct BackupOptions {
    /// Domyślnie [`Encryption::Same`].
    pub encryption: Encryption,
}

/// Ścieżka pliku WAL: `<plik bazy>-wal`.
fn wal_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push("-wal");
    PathBuf::from(p)
}

/// Katalog archiwum WAL musi istnieć już przy otwarciu: błąd zapisu segmentu nie przerywa commitów,
/// więc zła ścieżka wyszłaby na jaw dopiero przy próbie odtworzenia danych.
fn check_archive_dir(dir: &Path) -> Result<()> {
    use std::io::{Error as IoError, ErrorKind};
    let error = |kind, why: &str| Error::Io(IoError::new(kind, format!("WAL archive directory \"{}\" {why}", dir.display())));
    match std::fs::metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(error(ErrorKind::NotADirectory, "is not a directory")),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(error(ErrorKind::NotFound, "does not exist")),
        Err(e) => Err(error(e.kind(), &format!("cannot be opened: {e}"))),
    }
}

/// Otwarta baza danych. Plik jest blokowany na wyłączność (dla innych procesów i instancji).
///
/// `Db` jest `Send + Sync`: jedną instancję współdzielą wątki (np. przez `Arc<Db>`).
/// Czytelnicy ([`Db::read`]) nigdy nie czekają; pisarz ([`Db::begin`]) jest jeden naraz.
pub struct Db {
    pager: Pager,
    sql: sql::Shared,
    /// Blokady pojedynczych wierszy (`FOR UPDATE` w READ COMMITTED sterownika JDBC).
    locks: Arc<rowlock::Locks>,
    /// `LISTEN`/`NOTIFY`: kto czego słucha.
    hub: Arc<notify::Hub>,
    /// Zalogowane sesje ról.
    logins: Arc<sql::Logins>,
}

impl Db {
    /// Otwiera bazę, tworząc plik, jeśli nie istnieje. Jeśli po awarii został plik WAL,
    /// zatwierdzone w nim transakcje są odtwarzane.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        Self::open_with(path, Options::default())
    }

    pub fn open_with(path: impl AsRef<Path>, options: Options) -> Result<Db> {
        let path = path.as_ref();
        if let Some(dir) = &options.wal_archive {
            check_archive_dir(dir)?; // przed utworzeniem plików: nieudane otwarcie nie zostawia pustej bazy
        }
        let db = FileStorage::open(path, true)?; // najpierw blokada, potem WAL
        let wal = FileStorage::open(&wal_path(path), false)?;
        let mut db = Self::open_storage(Box::new(db), Box::new(wal), options)?;
        db.sql.lies_at(path);
        Ok(db)
    }

    /// Tworzy pustą bazę w pamięci: wszystko (SQL, transakcje, MVCC) działa jak w pliku, ale dane
    /// znikają razem z `Db`. Do testów i danych tymczasowych; współdzielenie między wątkami przez `Arc<Db>`.
    /// Zawartość można zapisać do pliku przez [`Db::backup_to`].
    ///
    /// ```
    /// let db = jadeite::Db::memory()?;
    /// db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn memory() -> Result<Db> {
        Self::memory_with(Options::default())
    }

    /// Czy baza jest szyfrowana.
    #[doc(hidden)]
    pub fn is_encrypted(&self) -> bool {
        self.pager.is_encrypted()
    }

    /// Jak [`Db::memory`], z opcjami. `password` i `wal_archive` nie mają tu sensu (nic nie trafia na dysk)
    /// i dają błąd `InvalidInput`; `sync` nie ma znaczenia.
    pub fn memory_with(options: Options) -> Result<Db> {
        let unsupported = |what: &str| {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("an in-memory database cannot have {what}"),
            ))
        };
        if options.password.is_some() {
            return Err(unsupported("a password"));
        }
        if options.wal_archive.is_some() {
            return Err(unsupported("a WAL archive"));
        }
        Self::open_storage(Box::new(MemStorage::new()), Box::new(MemStorage::new()), options)
    }

    pub(crate) fn open_storage(db: Box<dyn Storage>, wal: Box<dyn Storage>, options: Options) -> Result<Db> {
        let pager = Pager::open(db, wal, &options)?;
        let locks = Arc::new(rowlock::Locks::new(pager.holder(), pager.busy_timeout(), options.concurrent_writes));
        let db = Db { pager, sql: sql::Shared::default(), locks, hub: Arc::default(), logins: Arc::default() };
        db.bury_orphans();
        Ok(db)
    }

    /// Schematy tymczasowe pozostałe po awarii albo w kopii zapasowej. Gdy sprzątanie się nie uda (uszkodzony plik), bazę i tak da się otworzyć.
    fn bury_orphans(&self) {
        if let Ok(names) = sql::orphans(&mut self.pager.snapshot().view())
            && !names.is_empty()
        {
            let _ = self.bury(&names);
        }
    }

    fn bury(&self, names: &[String]) -> Result<()> {
        let _shield = interrupt::shield();
        let mut view = self.take_writer(rowlock::new_owner(), Some(Duration::ZERO))?;
        self.sql.bury(&mut view, names)?;
        // nikt nie czeka na te dane, więc bez fsync: po awarii posprząta je następne otwarcie
        view.commit_as(false)
    }

    /// Usuwa tabele tymczasowe zakończonych sesji, jeśli jakieś czekają i nikt teraz nie pisze.
    #[doc(hidden)]
    pub fn tidy(&self) {
        if !self.sql.graves.any() {
            return;
        }
        let names = self.sql.graves.take();
        match self.bury(&names) {
            Err(Error::Busy) => self.sql.graves.put_back(names),
            // po innym błędzie nie próbujemy w kółko: resztę usunie następne otwarcie
            result => debug_assert!(!matches!(result, Err(Error::Sql(_))), "{result:?}"),
        }
    }

    /// Numer ostatniej zatwierdzonej transakcji widocznej dla nowych odczytów. Rośnie o 1 z każdą transakcją,
    /// która coś zmieniła (i z każdym punktem przywracania), także po ponownym otwarciu bazy. To cel
    /// [`Until::Commit`] przy odtwarzaniu z archiwum WAL ([`restore`]).
    pub fn last_commit(&self) -> u64 {
        self.pager.last_commit()
    }

    /// Rozpoczyna transakcję czytającą: spójny snapshot stanu z chwili startu.
    /// Nie blokuje nikogo i na nikogo nie czeka.
    pub fn read(&self) -> ReadTransaction<'_> {
        ReadTransaction { snap: self.pager.snapshot(), db: self, started: sql::now(), session: None }
    }

    /// Rozpoczyna transakcję piszącą. Naraz może być tylko jedna – jeśli inna trwa,
    /// czeka do `busy_timeout`, potem zwraca [`Error::Busy`].
    pub fn begin(&self) -> Result<Transaction<'_>> {
        let owner = rowlock::new_owner();
        Ok(Transaction::new(self.writer_alone(owner, None)?, self, owner))
    }

    /// Jak [`begin`](Db::begin), ale bez czekania: gdy pisze ktoś inny, od razu [`Error::Busy`].
    /// Odpowiada `SELECT ... FOR UPDATE NOWAIT` (sterownik JDBC otwiera tak transakcję dla takiej instrukcji).
    pub fn try_begin(&self) -> Result<Transaction<'_>> {
        let owner = rowlock::new_owner();
        Ok(Transaction::new(self.writer_alone(owner, Some(Duration::ZERO))?, self, owner))
    }

    /// Pisarz do końca transakcji. Przy kilku piszących najpierw muszą skończyć ci, którzy mają zmiany: inaczej transakcja trafiłaby na ich
    /// blokady z pisarzem w ręku, a bez pisarza oni nie skończą.
    fn writer_alone(&self, owner: u64, timeout: Option<Duration>) -> Result<WriteView<'_>> {
        if !self.locks.concurrent {
            return self.writer(owner, timeout);
        }
        self.tidy();
        let timeout = timeout.unwrap_or(self.pager.busy_timeout());
        loop {
            let _gate = self.locks.wait_alone(owner, timeout)?;
            let view = self.take_writer(owner, Some(timeout))?;
            if !self.locks.others_changed(owner) {
                return Ok(view);
            }
        }
    }

    /// Pisarz dla transakcji `owner`. Bez własnych blokad wierszy najpierw osłona ([`rowlock::GRACE`]).
    /// `timeout`: `None` = `busy_timeout`.
    fn writer(&self, owner: u64, timeout: Option<Duration>) -> Result<WriteView<'_>> {
        self.tidy();
        self.locks.grace(owner)?;
        self.take_writer(owner, timeout)
    }

    /// Pisarz bez osłony (także dla `FOR UPDATE`, które bierze go tylko na chwilę).
    fn take_writer(&self, owner: u64, timeout: Option<Duration>) -> Result<WriteView<'_>> {
        let tracked = self.locks.any();
        if tracked {
            self.locks.enter_writer_wait(owner)?;
        }
        let view = match timeout {
            None => self.pager.begin(),
            Some(t) => self.pager.begin_within(t),
        };
        if tracked {
            self.locks.leave_writer_wait(owner);
        }
        let view = view?;
        view.set_holder(owner);
        Ok(view)
    }

    /// Instrukcja we własnej transakcji piszącej. Gdy trafi na cudzą blokadę wiersza, oddaje pisarza, czeka i zaczyna od nowa.
    fn autocommit<T>(&self, owner: u64, timeout: Option<Duration>, settings: &Settings, retry: bool, mut op: impl FnMut(&mut WriteView<'_>) -> Result<T>) -> Result<T> {
        // procedura z `COMMIT` nie może zacząć się od nowa, więc od razu ma bazę dla siebie
        let mut alone = !retry;
        loop {
            let mut view = if alone { self.writer_alone(owner, timeout)? } else { self.writer(owner, timeout)? };
            let notifier = settings.temp().map(|t| &t.notifier);
            let before = notifier.map(|n| n.mark()).unwrap_or_default();
            let cursors = settings.temp().map(|t| (&t.cursors, t.cursors.mark_all()));
            let notices = sql::notice_count();
            // instrukcja zacznie się od nowa, więc i jej powiadomienia
            let restart = || {
                if let Some(n) = notifier {
                    n.restore(before);
                }
                if let Some((list, before)) = &cursors {
                    list.restore_all(before);
                }
                sql::forget_notices(notices);
            };
            let guard = rowlock::enter(&self.locks, owner, Keep::Nothing, retry);
            let result = op(&mut view);
            let blocker = rowlock::take_retry();
            drop(guard);
            match (result, blocker) {
                (Err(_), Some(b)) if retry => {
                    drop(view);
                    restart();
                    self.locks.wait_owner(owner, b)?;
                }
                (Ok(_), _) if self.locks.concurrent && view.is_disruptive() && self.locks.others_changed(owner) => {
                    drop(view);
                    restart();
                    alone = true; // zmiana schematu zaczeka, aż skończą ci, którzy mają już swoje zmiany
                }
                (result, _) => {
                    let value = result?;
                    let turn = notifier.filter(|n| !n.in_block()).and_then(|n| n.turn());
                    view.commit_as(settings.waits_for_disk(self.pager.sync_mode()))?;
                    if let Some(t) = turn {
                        t.publish();
                    }
                    return Ok(value);
                }
            }
        }
    }

    /// Wstawia lub nadpisuje wartość (autocommit).
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut tx = self.begin()?;
        tx.put(key, value)?;
        tx.commit()
    }

    /// Odczyt z bieżącego snapshotu.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        BTree::new(self.pager.snapshot().view(), Root::Kv).get(key)
    }

    /// Usuwa klucz (autocommit). Zwraca `true`, jeśli istniał.
    pub fn delete(&self, key: &[u8]) -> Result<bool> {
        let mut tx = self.begin()?;
        let existed = tx.delete(key)?;
        tx.commit()?;
        Ok(existed)
    }

    /// Wykonuje instrukcję SQL zmieniającą dane lub schemat (autocommit) i zwraca liczbę
    /// zmienionych wierszy. Parametry `$1`, `$2`... podaje się po kolei:
    ///
    /// ```no_run
    /// # let db = jadeite::Db::open("app.jdt")?;
    /// db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL)", &[])?;
    /// db.execute("INSERT INTO users VALUES ($1, $2)", &[1.into(), "Ala".into()])?;
    /// for row in db.query("SELECT name FROM users WHERE id = $1", &[1.into()])? {
    ///     println!("{}", row?[0]);
    /// }
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    /// Tabele SQL i dane z [`Db::put`] są od siebie niezależne.
    ///
    /// `SET` i `RESET` wymagają sesji ([`Db::session`]); tutaj dają błąd. `BACKUP TO 'plik'` robi to samo co
    /// [`Db::backup_to`].
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<u64> {
        let p = self.sql.prepare(sql, params)?; // błąd składni bez czekania na pisarza
        if p.is_session_command() && !p.is_select() {
            p.session_command(None, None, self.pager.sync_mode(), None)?;
        }
        if let Some(path) = p.backup_target(params)? {
            return self.backup_to(path).map(|()| 0);
        }
        if p.is_script() {
            return self.session().execute(sql, params);
        }
        self.execute_prepared(&p, sql, params, &Settings::default(), rowlock::new_owner())
    }

    fn execute_prepared(&self, p: &sql::Prepared, sql: &str, params: &[Value], settings: &Settings, owner: u64) -> Result<u64> {
        if p.is_select() || p.is_explain() {
            return Err(sql::unexpected_rows());
        }
        if p.locks_tables().is_some() {
            return Err(sql::lock_outside_transaction());
        }
        if p.is_concurrent_index() {
            return self.run_concurrent_index(p, sql, params, settings, owner);
        }
        if p.counts_only() && !p.writes() {
            let snap = self.pager.snapshot();
            if !self.sql.calls_writer(&mut snap.view(), false, p)? {
                return sql::only_count(self.sql.query(Source::Snapshot { view: snap.view(), _guard: snap }, p, sql, params, None, settings)?);
            }
        }
        let n = self.run_prepared(p, sql, params, settings, owner)?.0;
        if p.is_vacuum() {
            self.pager.checkpoint_quiet()?;
        }
        Ok(n)
    }

    /// `CREATE/DROP INDEX CONCURRENTLY`: budowa odbywa się poza blokadą pisarza.
    fn run_concurrent_index(&self, p: &sql::Prepared, sql: &str, params: &[Value], settings: &Settings, owner: u64) -> Result<u64> {
        // Najpierw sprawdź, czy to `DROP INDEX CONCURRENTLY`.
        {
            let snap = self.pager.snapshot();
            let mut view = snap.view();
            if let Some(exists) = self.sql.concurrent_precheck_drop(&mut view, p, sql, params, settings)? {
                drop(view);
                drop(snap);
                if !exists {
                    return Ok(0);
                }
                let mut w = self.writer_alone(owner, None)?;
                self.sql.concurrent_finish_drop(&mut w, p, sql, params, settings)?;
                w.commit_as(settings.waits_for_disk(self.pager.sync_mode()))?;
                return Ok(0);
            }
        }
        // `CREATE INDEX CONCURRENTLY`: faza 1 (krótka walidacja + obserwator pod wyłącznym pisarzem,
        // żeby żaden wcześniejszy brudnopis `concurrent_writes` nie miał niezatwierdzonych zmian przed założeniem obserwatora).
        let (table, ix, base_lsn, encrypted, watch) = {
            let mut w = self.writer_alone(owner, None)?;
            match self.sql.concurrent_prepare_create(&mut w, p, sql, params, settings)? {
                sql::PreparedCreate::AlreadyExists => return Ok(0),
                sql::PreparedCreate::Ready { table, ix, base_lsn, encrypted } => {
                    let watch = self.pager.watch_root(table.root);
                    (table, ix, base_lsn, encrypted, watch)
                }
            }
        };
        // Faza 2: ciężkie skanowanie i sortowanie / budowa HNSW na snapshocie bez blokady pisarza.
        self.pager.ensure_visible(base_lsn)?;
        let built = {
            let snap = self.pager.snapshot();
            let mut view = snap.view();
            self.sql.concurrent_build(&mut view, sql, params, settings, &table, &ix, encrypted)?
        };
        // Faza 3: krótkie przejęcie pisarza, wyrejestrowanie obserwatora przed wstawieniem stron indeksu,
        // podpięcie gotowego indeksu i nadrobienie zmian.
        let mut w = self.writer_alone(owner, None)?;
        let (dirty_keys, rescan) = watch.take();
        drop(watch);
        self.sql.concurrent_finish_create(&mut w, p, sql, params, settings, &table, *ix, built, dirty_keys, rescan)?;
        w.commit_as(settings.waits_for_disk(self.pager.sync_mode()))?;
        Ok(0)
    }

    /// Instrukcja zmieniająca dane we własnej transakcji: liczba wierszy i ewentualny wynik.
    fn run_prepared(&self, p: &sql::Prepared, sql: &str, params: &[Value], settings: &Settings, owner: u64) -> Result<(u64, Option<Rows<'static>>)> {
        let tx_control = p.may_commit();
        self.autocommit(owner, None, settings, !tx_control, |view| self.sql.run(view, p, sql, params, None, settings, None, tx_control))
    }

    /// Wykonuje SELECT we własnym snapshocie. Wiersze są czytane w miarę pobierania;
    /// dopóki wynik żyje, snapshot jest aktywny.
    ///
    /// Przyjmuje też INSERT/UPDATE/DELETE z `RETURNING` i SELECT z `nextval` – wykonują się
    /// od razu w całości, jako osobna transakcja pisząca.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Rows<'_>> {
        let p = self.sql.prepare(sql, params)?;
        if p.is_session_command() {
            return p.session_command(None, None, self.pager.sync_mode(), None)?.ok_or_else(sql::no_rows)?.into_ready();
        }
        let rows = self.query_prepared(&p, sql, params, &Settings::default(), rowlock::new_owner())?;
        if p.notifies() { rows.into_ready() } else { Ok(rows) } // bez sesji to błąd, i to od razu
    }

    fn query_prepared(&self, p: &sql::Prepared, sql: &str, params: &[Value], settings: &Settings, owner: u64) -> Result<Rows<'_>> {
        if p.is_call() {
            return self.run_prepared(p, sql, params, settings, owner)?.1.ok_or_else(sql::no_rows)?.into_ready();
        }
        if !p.returns_rows() {
            return Err(if p.runs_prepared() { p.outside_session() } else { sql::no_rows() });
        }
        if !p.writes() {
            let snap = self.pager.snapshot();
            if !self.sql.calls_writer(&mut snap.view(), false, p)? {
                return self.sql.query(Source::Snapshot { view: snap.view(), _guard: snap }, p, sql, params, None, settings);
            }
        }
        // `FOR UPDATE` blokuje tylko na czas instrukcji: wiersze sprawdza z cudzymi blokadami (NOWAIT, SKIP LOCKED), nie zapisuje ich
        let lock = p.lock().filter(|l| l.nowait);
        let nowait = lock.map(|_| Duration::ZERO);
        let rows = self.autocommit(owner, nowait, settings, true, |view| {
            let rows = self.sql.run(view, p, sql, params, None, settings, None, false)?.1.ok_or_else(sql::no_rows)?;
            rows.into_ready()
        });
        rows.map_err(|e| match e {
            Error::Busy if let Some(l) = lock => crate::error::sql_err("55P03", l.unavailable()),
            e => e,
        })
    }

    /// Indeksy wszystkich tabel (z kluczami głównymi) w bieżącym stanie bazy, bez tabel tymczasowych.
    pub fn indexes(&self) -> Result<Vec<IndexInfo>> {
        self.sql.indexes(&mut self.pager.snapshot().view(), false, &Settings::default())
    }

    /// Opisuje instrukcję SQL bez jej wykonania: liczba parametrów, czy zwraca wiersze i czy
    /// wymaga transakcji piszącej. Błąd składni wychodzi tutaj (z pozycją), jak przy wykonaniu.
    pub fn describe(&self, sql: &str) -> Result<StatementInfo> {
        self.sql.describe_with(&mut self.pager.snapshot().view(), sql)
    }

    /// Iteruje po kluczach w zakresie, rosnąco (we własnym snapshocie).
    pub fn range(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        let snap = self.pager.snapshot();
        Iter::new(Source::Snapshot { view: snap.view(), _guard: snap }, Root::Kv, start, end)
    }

    /// Iteruje po wszystkich kluczach, rosnąco.
    pub fn iter(&self) -> Iter<'_> {
        self.range(Bound::Unbounded, Bound::Unbounded)
    }

    /// Iteruje po kluczach zaczynających się od `prefix`.
    pub fn prefix(&self, prefix: &[u8]) -> Iter<'_> {
        let snap = self.pager.snapshot();
        prefix_iter(Source::Snapshot { view: snap.view(), _guard: snap }, prefix)
    }

    /// Kopiuje zatwierdzone transakcje z WAL do pliku bazy i czyści WAL (gdy żaden
    /// czytelnik nie trzyma starszego snapshotu). Dzieje się to też samo (gdy WAL urośnie
    /// do rozmiaru bazy, ale najmniej do 16, a najwyżej do 128 MiB) i przy zamknięciu. W trybie [`SyncMode::Normal`] to także punkt trwałości.
    pub fn checkpoint(&self) -> Result<()> {
        self.pager.checkpoint()
    }

    /// Zmienia hasło zaszyfrowanej bazy. Trwa tyle co otwarcie, niezależnie od rozmiaru bazy:
    /// dane szyfruje osobny klucz, a hasło chroni tylko jego. Kto ma kopię pliku sprzed
    /// zmiany i stare hasło, nadal odczyta tę kopię (i zna klucz danych).
    pub fn change_password(&self, new: impl Into<Password>) -> Result<()> {
        self.pager.change_password(&new.into())
    }

    /// Zapisuje spójną kopię bazy (stan z chwili wywołania) do nowego pliku `path`, który daje
    /// się otworzyć jak każda baza. W trakcie inni mogą dalej czytać i pisać. Kopia ma to samo
    /// szyfrowanie i hasło co baza; inne – przez [`Db::backup_with`].
    ///
    /// Istniejący plik nie jest nadpisywany (błąd `AlreadyExists`). Przerwana kopia nie zostawia
    /// pliku `path` (najwyżej `<path>-partial`, zastępowany przy następnej próbie).
    ///
    /// ```no_run
    /// # let db = jadeite::Db::open("app.jdt")?;
    /// db.backup_to("app-2026-12-09.jdt")?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn backup_to(&self, path: impl AsRef<Path>) -> Result<()> {
        self.backup_with(path, BackupOptions::default())
    }

    /// Kopia z opcjami, np. zaszyfrowana kopia zwykłej bazy (po zamknięciu bazy kopia może
    /// zastąpić oryginał):
    ///
    /// ```no_run
    /// use jadeite::{BackupOptions, Db, Encryption};
    /// # let db = Db::open("app.jdt")?;
    /// db.backup_with("secure.jdt", BackupOptions { encryption: Encryption::Password("tajne".into()) })?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn backup_with(&self, path: impl AsRef<Path>, options: BackupOptions) -> Result<()> {
        backup::backup(self, path.as_ref(), options)
    }

    /// Zamyka bazę (z checkpointem), zwracając ewentualny błąd zapisu
    /// (zwykłe `drop` robi to samo, ale błąd ignoruje).
    pub fn close(self) -> Result<()> {
        self.checkpoint()
    }

    /// Sprawdza całą strukturę pliku (w bieżącym snapshocie).
    /// Odpowiednik `PRAGMA integrity_check` z SQLite.
    pub fn check_integrity(&self) -> Result<TreeStats> {
        self.read().check_integrity()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.tidy();
        let _ = self.pager.checkpoint();
    }
}

fn prefix_iter<'a>(source: Source<'a>, prefix: &[u8]) -> Iter<'a> {
    let mut it = Iter::new(source, Root::Kv, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(btree::prefix_end(prefix));
    it
}

/// Transakcja czytająca: widzi stan bazy z chwili rozpoczęcia, niezależnie od późniejszych
/// commitów. Dowolnie wiele naraz, z wielu wątków; nie blokuje pisarza.
///
/// Odpowiednik izolacji SNAPSHOT / REPEATABLE READ: dwa odczyty w tej samej transakcji
/// zawsze dają ten sam wynik.
pub struct ReadTransaction<'db> {
    snap: Snapshot<'db>,
    db: &'db Db,
    /// Wynik `now()` w całej transakcji.
    started: i64,
    /// Sesja, z której pochodzi (ustawienia `SET`); `None` = [`Db::read`].
    session: Option<SessionHandle>,
}

impl ReadTransaction<'_> {
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        BTree::new(self.snap.view(), Root::Kv).get(key)
    }

    pub fn range(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        Iter::new(Source::View(self.snap.view()), Root::Kv, start, end)
    }

    pub fn iter(&self) -> Iter<'_> {
        self.range(Bound::Unbounded, Bound::Unbounded)
    }

    pub fn prefix(&self, prefix: &[u8]) -> Iter<'_> {
        prefix_iter(Source::View(self.snap.view()), prefix)
    }

    /// Sprawdzenie integralności tego snapshotu.
    pub fn check_integrity(&self) -> Result<TreeStats> {
        sql::check_database(self.snap.view(), &self.db.sql)
    }

    /// Indeksy widoczne w tym snapshocie – patrz [`Db::indexes`].
    pub fn indexes(&self) -> Result<Vec<IndexInfo>> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.indexes(&mut self.snap.view(), false, &settings)
    }

    /// Typy parametrów `$n` i kolumny wyniku instrukcji bez jej wykonania (sterownik JDBC). Typ parametru daje wartość z `params`, a dla NULL-a – miejsce
    /// w instrukcji; parametr bez kontekstu to tekst.
    #[doc(hidden)]
    pub fn describe(&self, sql: &str, params: &[Value]) -> Result<Description> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.describe_in(&mut self.snap.view(), false, sql, params, &settings)
    }

    /// Wartości parametrów zależne od typu oczekiwanego przez instrukcję (sterownik JDBC) – patrz [`Open`].
    #[doc(hidden)]
    pub fn settle(&self, sql: &str, params: &mut [Value], open: Vec<(usize, Open)>, settled: &mut Settled) -> Result<()> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.settle_in(&mut self.snap.view(), false, sql, params, open, &settings, settled)
    }

    /// `EXECUTE` zamienione na przygotowaną instrukcję i wartości jej parametrów.
    #[doc(hidden)]
    pub fn expand(&self, sql: &str, params: &[Value]) -> Result<(String, Vec<Value>)> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        let p = self.db.sql.prepare(sql, params)?;
        self.db.sql.expand(&mut self.snap.view(), false, &p, sql, params, &settings)
    }

    /// SELECT na tym snapshocie – patrz [`Db::query`]. Także `SHOW`; `SET` wykonuje sesja
    /// ([`Session::execute`]).
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Rows<'_>> {
        let p = self.db.sql.prepare(sql, params)?;
        if p.is_session_command() {
            if !p.is_select() {
                return Err(sql::no_rows());
            }
            let view = &mut self.snap.view();
            let known = self.db.sql.role_source(view);
            let rows = match &self.session {
                Some(h) => p.session_command_in(h, self.db.pager.sync_mode(), known)?.1,
                None => p.session_command(None, None, self.db.pager.sync_mode(), Some(known))?,
            };
            return rows.ok_or_else(sql::no_rows)?.into_ready();
        }
        if p.runs_prepared() {
            let (text, values) = self.expand(sql, params)?;
            return self.query(&text, &values);
        }
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.query(Source::View(self.snap.view()), &p, sql, params, Some(self.started), &settings)
    }
}

/// Transakcja pisząca: zmiany są widoczne w niej od razu, a dla innych i na dysku dopiero
/// po [`commit`](Transaction::commit) – wszystkie naraz albo żadna.
///
/// Odpowiednik JDBC z `setAutoCommit(false)`. Porzucenie bez `commit` (koniec zasięgu,
/// błąd z `?`) wycofuje transakcję – jak try-with-resources, które woła `rollback()`.
/// Naraz jest tylko jedna transakcja pisząca, więc zapisy są w pełni serializowalne.
///
/// Błędy walidacji (`KeyTooLarge`, `ValueTooLarge`) nie przerywają transakcji. Błąd zapisu
/// lub uszkodzenie danych wycofuje ją od razu; kolejne operacje zwracają
/// [`Error::TransactionAborted`].
pub struct Transaction<'db> {
    /// `None` po przerwaniu przez błąd (bez savepointów – jest tylko rollback).
    view: Option<WriteView<'db>>,
    db: &'db Db,
    /// Wynik `now()` w całej transakcji.
    started: i64,
    /// Ustawienia `SET` w tej transakcji.
    scope: Scope,
    /// Sprawdzenia ograniczeń DEFERRABLE czekające na `commit`.
    deferred: Deferred,
    /// Savepointy od najstarszego; ta sama nazwa może wystąpić kilka razy (działa ostatnia, jak w PostgreSQL).
    savepoints: Vec<SavepointMark>,
    /// Błąd przy istniejących savepointach: transakcja czeka na `ROLLBACK TO SAVEPOINT` albo rollback.
    failed: bool,
    /// Właściciel blokad wierszy: własne blokady nie przeszkadzają w zapisie.
    owner: u64,
    /// Brudnopis: pisarz jest tu tylko w trakcie instrukcji.
    draft: bool,
    /// Transakcja zaczęła jako brudnopis.
    drafted: bool,
    /// Wsad: pisarz zostaje między instrukcjami, póki nie trzeba na nikogo czekać.
    held: bool,
    replayed: usize,
}

struct SavepointMark {
    name: String,
    pages: Pages,
    settings: ScopeMark,
    deferred: Deferred,
}

/// Stan stron w chwili savepointu.
enum Pages {
    Full(pager::Mark),
    /// Miejsce w dzienniku brudnopisu.
    Draft(draft::Place),
}

/// Co ma zrobić transakcja po instrukcji wykonanej w brudnopisie.
enum After<T> {
    Done(T),
    /// Trafiła na blokadę tej transakcji: poczekać i zacząć od nowa.
    Wait(u64),
    /// Trafiła na zajętą blokadę doradczą: tak samo.
    Advisory(advisory::Key, bool),
    /// Trzeba mieć bazę dla siebie i zacząć od nowa.
    Alone,
}

/// Ile zmian transakcja może w sumie powtórzyć przy przenoszeniu brudnopisu, zanim weźmie pisarza na stałe. Bez tego transakcja z tysiącami
/// małych instrukcji obok innych piszących spędzałaby coraz więcej czasu na powtarzaniu.
const MAX_REPLAYED: usize = 100_000;

impl<'db> Transaction<'db> {
    fn new(view: WriteView<'db>, db: &'db Db, owner: u64) -> Self {
        Transaction {
            view: Some(view),
            db,
            started: sql::now(),
            scope: Scope::Detached(None),
            deferred: Deferred::default(),
            savepoints: Vec::new(),
            failed: false,
            owner,
            draft: false,
            drafted: false,
            held: false,
            replayed: 0,
        }
    }

    /// Transakcja, która oddaje pisarza między instrukcjami ([`Options::concurrent_writes`]).
    fn concurrent(mut self) -> Self {
        (self.draft, self.drafted) = (true, true);
        self
    }

    /// Widok do dalszej pracy albo [`Error::TransactionAborted`] po błędzie.
    fn view(&mut self) -> Result<&mut WriteView<'db>> {
        match &mut self.view {
            Some(v) if !self.failed => Ok(v),
            _ => Err(Error::TransactionAborted),
        }
    }

    /// Po błędzie: bez savepointów rollback od razu, z nimi – czekamy na `ROLLBACK TO SAVEPOINT`
    /// (drzewo mogło zostać zmienione do połowy, ale powrót do savepointu porzuca te zmiany).
    fn fail(&mut self) {
        if self.savepoints.is_empty() {
            self.view = None; // Drop widoku = rollback
        } else {
            self.failed = true;
            self.park();
        }
    }

    /// Tworzy savepoint `name` – jak SQL `SAVEPOINT name`. Do niego można później wrócić
    /// ([`rollback_to`](Transaction::rollback_to)), porzucając późniejsze zmiany (także `SET`), albo go
    /// zwolnić ([`release`](Transaction::release)). Nazwa może się powtarzać – działa najnowszy savepoint
    /// o tej nazwie.
    ///
    /// Po błędzie SQL transakcja z savepointem nie jest wycofywana od razu: dalsze operacje dają
    /// [`Error::TransactionAborted`], dopóki `rollback_to` nie przywróci stanu sprzed błędu (jak w PostgreSQL).
    ///
    /// ```
    /// let db = jadeite::Db::memory()?;
    /// db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    /// let mut tx = db.begin()?;
    /// tx.execute("INSERT INTO t VALUES (1)", &[])?;
    /// tx.savepoint("a")?;
    /// assert!(tx.execute("INSERT INTO t VALUES (1)", &[]).is_err()); // duplikat
    /// tx.rollback_to("a")?;
    /// tx.execute("INSERT INTO t VALUES (2)", &[])?;
    /// tx.commit()?; // w tabeli 1 i 2
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn savepoint(&mut self, name: &str) -> Result<()> {
        let draft = self.draft;
        let view = self.view()?;
        let pages = if draft { Ok(Pages::Draft(view.place())) } else { view.savepoint().map(Pages::Full) };
        match pages {
            Ok(pages) => {
                let settings = self.scope.mark();
                self.savepoints.push(SavepointMark { name: name.to_string(), pages, settings, deferred: self.deferred.clone() });
                Ok(())
            }
            Err(e) => {
                self.fail();
                Err(e)
            }
        }
    }

    /// Wraca do savepointu `name` (`ROLLBACK TO SAVEPOINT`): zmiany danych, schematu i ustawień po nim
    /// znikają, późniejsze savepointy też; sam savepoint zostaje. Działa także po błędzie – transakcja
    /// znów przyjmuje instrukcje. Nieznana nazwa → błąd `3B001`.
    pub fn rollback_to(&mut self, name: &str) -> Result<()> {
        let Some(view) = self.view.as_mut() else { return Err(Error::TransactionAborted) };
        let Some(i) = self.savepoints.iter().rposition(|s| s.name == name) else {
            self.fail();
            return Err(sql::no_savepoint(name));
        };
        let mark = &self.savepoints[i];
        let kept = match &mark.pages {
            Pages::Full(m) => {
                view.rollback_to(m);
                sql::keep_sequences(view)
            }
            Pages::Draft(place) => {
                view.undo_to(*place); // sekwencje zapisze commit
                view.park();
                Ok(())
            }
        };
        self.scope.restore(&mark.settings);
        self.deferred = mark.deferred.clone();
        self.savepoints.truncate(i + 1);
        self.failed = false;
        if kept.is_err() {
            self.view = None; // katalog mógł zostać zmieniony do połowy
        }
        kept
    }

    /// Zwalnia savepoint `name` i późniejsze (`RELEASE SAVEPOINT`); ich zmiany zostają w transakcji.
    /// Nieznana nazwa → błąd `3B001`.
    pub fn release(&mut self, name: &str) -> Result<()> {
        self.view()?;
        let Some(i) = self.savepoints.iter().rposition(|s| s.name == name) else {
            self.fail();
            return Err(sql::no_savepoint(name));
        };
        self.savepoints.truncate(i);
        Ok(())
    }

    /// Instrukcja savepointu podana jako SQL.
    fn savepoint_command(&mut self, c: &SavepointCommand) -> Result<()> {
        match c {
            SavepointCommand::Create(name) => self.savepoint(name),
            SavepointCommand::RollbackTo(name) => self.rollback_to(name),
            SavepointCommand::Release(name) => self.release(name),
        }
    }

    /// Przygotowuje instrukcję w transakcji: błąd składni przerywa ją jak każdy błąd, a po błędzie
    /// przechodzi tylko `ROLLBACK TO SAVEPOINT`.
    fn prepare(&mut self, sql: &str, params: &[Value]) -> Result<sql::Prepared> {
        if self.view.is_none() {
            return Err(Error::TransactionAborted);
        }
        match self.db.sql.prepare(sql, params) {
            Ok(p) if self.failed && !matches!(p.savepoint(), Some(SavepointCommand::RollbackTo(_))) => Err(Error::TransactionAborted),
            Ok(p) => Ok(p),
            Err(_) if self.failed => Err(Error::TransactionAborted),
            Err(e) => {
                self.fail();
                Err(e)
            }
        }
    }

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

    /// Iteruje po kluczach w zakresie (widzi zmiany tej transakcji). Iterator przerwanej
    /// transakcji od razu zwraca [`Error::TransactionAborted`].
    pub fn range(&mut self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        match self.solo().and_then(|()| self.view()) {
            Ok(v) => Iter::new(Source::Borrowed(v), Root::Kv, start, end),
            Err(e) => Iter::failed(e),
        }
    }

    pub fn iter(&mut self) -> Iter<'_> {
        self.range(Bound::Unbounded, Bound::Unbounded)
    }

    pub fn prefix(&mut self, prefix: &[u8]) -> Iter<'_> {
        match self.solo().and_then(|()| self.view()) {
            Ok(v) => prefix_iter(Source::Borrowed(v), prefix),
            Err(e) => Iter::failed(e),
        }
    }

    /// Instrukcja zmieniająca dane lub schemat w tej transakcji. Zwraca liczbę zmienionych wierszy.
    ///
    /// Jak w PostgreSQL: **każdy błąd SQL przerywa całą transakcję** (także błąd składni) –
    /// dalsze operacje i `commit` zwracają [`Error::TransactionAborted`]. Wyjątek: transakcja
    /// z savepointem czeka na `ROLLBACK TO SAVEPOINT` ([`savepoint`](Transaction::savepoint)).
    ///
    /// `SET` zmienia ustawienia sesji (rollback je przywraca), `SET LOCAL` – tylko do końca transakcji.
    /// Transakcja z [`Db::begin`] nie ma sesji, więc przyjmuje tylko `SET LOCAL`.
    /// `SAVEPOINT`, `ROLLBACK TO SAVEPOINT` i `RELEASE SAVEPOINT` działają jak odpowiednie metody.
    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64> {
        let (db, started) = (self.db, self.started);
        let p = self.prepare(sql, params)?;
        if p.drives_transaction() {
            return self.drive(&p, sql, params);
        }
        self.sql(|view, scope, deferred| {
            if p.is_select() || p.is_explain() {
                return Err(sql::unexpected_rows());
            }
            if p.is_vacuum() {
                return Err(sql::vacuum_in_transaction());
            }
            if let Some(err) = p.concurrent_index_in_transaction() {
                return Err(err);
            }
            if p.is_backup() {
                return Err(sql::backup_in_transaction());
            }
            if p.is_session_command() {
                if p.is_prepare() {
                    let private = view.schema_changed();
                    db.sql.define(view, private, &p, sql, &scope.current())?;
                    return Ok(0);
                }
                if p.discards_all() {
                    return Err(sql::discard_in_transaction());
                }
                return Ok(scope.command(&p, db.pager.sync_mode(), db.sql.role_source(view))?.0);
            }
            Ok(db.sql.run(view, &p, sql, params, Some(started), &scope.current(), Some(deferred), false)?.0)
        })
    }

    /// `EXECUTE` zamienione na przygotowaną instrukcję i wartości jej parametrów. Błąd przerywa transakcję.
    #[doc(hidden)]
    #[cold]
    pub fn expand(&mut self, sql: &str, params: &[Value]) -> Result<(String, Vec<Value>)> {
        let db = self.db;
        let p = self.prepare(sql, params)?;
        self.sql(|view, scope, _| {
            let private = view.schema_changed();
            db.sql.expand(view, private, &p, sql, params, &scope.current())
        })
    }

    /// `SAVEPOINT` i podobne, `EXECUTE` oraz `RUNSCRIPT`. Osobno i pod jednym warunkiem: drugi warunek w `execute` zwalniał `UPDATE` po kluczu o 9%.
    #[cold]
    #[inline(never)]
    fn drive(&mut self, p: &Prepared, sql: &str, params: &[Value]) -> Result<u64> {
        if p.runs_prepared() {
            let (text, values) = self.expand(sql, params)?;
            return self.execute(&text, &values);
        }
        match p.savepoint() {
            Some(c) => self.savepoint_command(c).map(|()| 0),
            None => self.run_script(p, params),
        }
    }

    /// SELECT widzący zmiany tej transakcji albo zmiana z `RETURNING`. Wynik jest liczony od
    /// razu w całości, więc ewentualny błąd (przerywający transakcję, jak w
    /// [`execute`](Transaction::execute)) wychodzi tutaj, a wiersze można czytać, zmieniając
    /// w pętli dane tą samą transakcją.
    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<Rows<'static>> {
        let (db, started) = (self.db, self.started);
        let p = self.prepare(sql, params)?;
        if p.runs_prepared() {
            let (text, values) = self.expand(sql, params)?;
            return self.query(&text, &values);
        }
        self.sql(|view, scope, deferred| {
            if !p.returns_rows() && !p.is_call() {
                return Err(sql::no_rows());
            }
            if p.is_session_command() {
                return scope.command(&p, db.pager.sync_mode(), db.sql.role_source(view))?.1.ok_or_else(sql::no_rows);
            }
            db.sql.run(view, &p, sql, params, Some(started), &scope.current(), Some(deferred), false)?.1.ok_or_else(sql::no_rows)
        })
    }

    /// Instrukcja ze skryptu ([`Loader`]): liczba zmienionych wierszy; wynik zapytania przepada.
    pub(crate) fn script_statement(&mut self, sql: &str, params: &[Value]) -> Result<u64> {
        let p = self.prepare(sql, params)?;
        if p.runs_prepared() {
            let (text, values) = self.expand(sql, params)?;
            return self.script_statement(&text, &values);
        }
        if p.is_call() || !p.returns_rows() {
            return self.execute(sql, params);
        }
        self.query(sql, params).map(|_| 0)
    }

    /// Dlaczego skrypt ma pominąć tę instrukcję o właścicielu albo uprawnieniach (`None` = wykonać): brak roli albo rodzaj obiektu,
    /// którego nie mamy (`GRANT ... ON LANGUAGE`).
    pub(crate) fn unusable_roles(&mut self, sql: &str) -> Result<Option<String>> {
        let db = self.db;
        self.sql(|view, _, _| {
            let private = view.schema_changed();
            match db.sql.missing_role(view, private, sql) {
                Ok(role) => Ok(role.map(|r| format!("role \"{r}\" does not exist in this database"))),
                Err(Error::Sql(e)) if e.code == "0A000" => Ok(Some(e.message)),
                Err(Error::Sql(_)) => Ok(None), // ten sam błąd zgłosi wykonanie
                Err(e) => Err(e),
            }
        })
    }

    /// Przygotowuje instrukcję dla wsadu JDBC: `Some(p)` tylko dla zwykłej zmiany danych/DDL (bez `SELECT`, `CALL`,
    /// `SAVEPOINT`, `SET`, `VACUUM`, `BACKUP`).
    #[doc(hidden)]
    pub fn prepare_for_batch(&mut self, sql: &str, params: &[Value]) -> Result<Option<sql::Prepared>> {
        let p = self.prepare(sql, params)?;
        if p.drives_transaction()
            || p.is_select()
            || p.is_vacuum()
            || p.is_concurrent_index()
            || p.is_backup()
            || p.is_session_command()
            || p.is_call()
            || p.returns_rows()
        {
            return Ok(None);
        }
        Ok(Some(p))
    }

    /// Wykonuje przygotowaną wcześniej instrukcję wsadu (bez ponownego szukania w pamięci parsera).
    #[doc(hidden)]
    pub fn execute_prepared(&mut self, p: &sql::Prepared, sql: &str, params: &[Value]) -> Result<u64> {
        let (db, started) = (self.db, self.started);
        self.sql(|view, scope, deferred| {
            p.validate_params(params)?;
            Ok(db.sql.run(view, p, sql, params, Some(started), &scope.current(), Some(deferred), false)?.0)
        })
    }

    /// `CALL` razem z wierszem parametrów `OUT`, jeśli procedura je ma (dla sterownika JDBC).
    #[doc(hidden)]
    pub fn call(&mut self, sql: &str, params: &[Value]) -> Result<Option<Rows<'static>>> {
        let (db, started) = (self.db, self.started);
        let p = self.prepare(sql, params)?;
        self.sql(|view, scope, deferred| Ok(db.sql.run(view, &p, sql, params, Some(started), &scope.current(), Some(deferred), false)?.1))
    }

    /// Indeksy z uwzględnieniem zmian schematu tej transakcji – patrz [`Db::indexes`].
    /// Błąd odczytu przerywa transakcję, jak w [`execute`](Transaction::execute).
    pub fn indexes(&mut self) -> Result<Vec<IndexInfo>> {
        let db = self.db;
        self.sql(|view, scope, _| {
            let private = view.schema_changed();
            db.sql.indexes(view, private, &scope.current())
        })
    }

    /// Jak [`ReadTransaction::describe`], ze zmianami schematu tej transakcji. Błąd ją przerywa, jak każdy błąd SQL.
    #[doc(hidden)]
    pub fn describe(&mut self, sql: &str, params: &[Value]) -> Result<Description> {
        let db = self.db;
        self.sql(|view, scope, _| {
            let private = view.schema_changed();
            db.sql.describe_in(view, private, sql, params, &scope.current())
        })
    }

    /// Jak [`ReadTransaction::settle`], ze zmianami schematu tej transakcji. Niczego nie zapisuje i jej nie przerywa.
    #[doc(hidden)]
    pub fn settle(&mut self, sql: &str, params: &mut [Value], open: Vec<(usize, Open)>, settled: &mut Settled) -> Result<()> {
        let db = self.db;
        let settings = self.scope.current();
        self.resume()?;
        let view = self.view()?;
        let private = view.schema_changed();
        let result = db.sql.settle_in(view, private, sql, params, open, &settings, settled);
        self.park();
        result
    }

    /// Instrukcja SQL w tej transakcji. Gdy trafi na cudzą blokadę wiersza, a transakcja jeszcze nic nie zmieniła, pisarz wraca
    /// na czas czekania (inni piszą dalej), a instrukcja wykonuje się od nowa; inaczej czeka z pisarzem w ręku.
    fn sql<T>(&mut self, mut op: impl FnMut(&mut WriteView<'_>, &mut Scope, &Mutex<Deferred>) -> Result<T>) -> Result<T> {
        if self.draft {
            // `None` = od teraz zwykła transakcja z pisarzem w ręku
            if let Some(value) = self.draft_sql(&mut op, false)? {
                return Ok(value);
            }
        }
        loop {
            let view = match &mut self.view {
                Some(v) if !self.failed => v,
                _ => return Err(Error::TransactionAborted),
            };
            let retry = self.savepoints.is_empty() && view.untouched();
            let guard = rowlock::enter(&self.db.locks, self.owner, Keep::Nothing, retry);
            let before = retry.then(|| self.deferred.clone());
            let deferred = Mutex::new(std::mem::take(&mut self.deferred));
            // Panika w środku instrukcji (łapie ją np. warstwa JDBC) zostawia transakcję przerwaną, a nie zmienioną do połowy.
            self.failed = true;
            let result = op(view, &mut self.scope, &deferred);
            self.failed = false;
            self.deferred = deferred.into_inner().unwrap_or_else(|e| e.into_inner());
            let blocker = rowlock::take_retry();
            drop(guard);
            if let (Err(_), Some(b)) = (&result, blocker) {
                self.view = None; // rollback: przed tą instrukcją nic się nie zmieniło
                self.deferred = before.unwrap_or_default();
                self.db.locks.wait_owner(self.owner, b)?;
                self.view = Some(self.db.writer(self.owner, None)?);
                continue;
            }
            if result.is_err() {
                self.fail();
            }
            return result;
        }
    }

    /// Instrukcja w brudnopisie: pisarz jest potrzebny tylko na jej czas. `None` = nie da się jej tak wykonać; transakcja ma już pisarza na stałe,
    /// a instrukcję trzeba zacząć od nowa. `keep` = zostawia pisarza także po udanej instrukcji (zatwierdzanie).
    #[cold]
    #[inline(never)]
    fn draft_sql<T>(&mut self, op: &mut impl FnMut(&mut WriteView<'_>, &mut Scope, &Mutex<Deferred>) -> Result<T>, keep: bool) -> Result<Option<T>> {
        let db = self.db;
        loop {
            self.resume()?;
            let settings = self.scope.current();
            let before = (settings.temp().map(|t| t.before_statement()), self.deferred.clone(), sql::notice_count());
            let place = self.view()?.place();
            let next = match self.draft_step(op) {
                Ok(next) => next,
                Err(e) => {
                    self.fail();
                    return Err(e);
                }
            };
            if let After::Done(value) = next {
                if !keep {
                    self.park();
                }
                return Ok(Some(value));
            }
            let view = self.view()?;
            view.undo_to(place);
            if let (Some(t), Some(mark)) = (settings.temp(), &before.0) {
                t.undo_statement(mark);
            }
            self.deferred = before.1;
            sql::forget_notices(before.2);
            let result = match next {
                After::Wait(owner) => {
                    if let Some(v) = &mut self.view {
                        v.park();
                    }
                    self.db.locks.wait_owner(self.owner, owner)
                }
                After::Advisory(key, shared) => {
                    if let Some(v) = &mut self.view {
                        v.park();
                    }
                    settings.temp().map_or(Ok(()), |t| t.advisory.wait(db.sql.advisory(), key, shared))
                }
                _ => self.solo(),
            };
            if let Err(e) = result {
                self.fail();
                return Err(e);
            }
            if !self.draft {
                return Ok(None);
            }
        }
    }

    /// Jedno wykonanie instrukcji w brudnopisie, z pisarzem w ręku.
    fn draft_step<T>(&mut self, op: &mut impl FnMut(&mut WriteView<'_>, &mut Scope, &Mutex<Deferred>) -> Result<T>) -> Result<After<T>> {
        let locks = &self.db.locks;
        let Some(view) = self.view.as_mut().filter(|_| !self.failed) else { return Err(Error::TransactionAborted) };
        let guard = rowlock::enter(locks, self.owner, Keep::Changes, true);
        let deferred = Mutex::new(std::mem::take(&mut self.deferred));
        self.failed = true; // panika zostawia transakcję przerwaną, jak w `sql`
        let result = op(view, &mut self.scope, &deferred);
        self.failed = false;
        self.deferred = deferred.into_inner().unwrap_or_else(|e| e.into_inner());
        let (blocker, whole, advisory) = (rowlock::take_retry(), rowlock::take_whole(), rowlock::take_advisory());
        drop(guard);
        if let Scope::Session { handle, .. } = &self.scope {
            handle.keep_locks(locks);
        }
        if whole {
            return Ok(After::Alone);
        }
        match (result, blocker) {
            (Err(_), Some(b)) => Ok(After::Wait(b)),
            (Err(_), None) if let Some((key, shared)) = advisory => Ok(After::Advisory(key, shared)),
            (Err(e), None) => Err(e),
            (Ok(value), _) => {
                if view.is_unlogged() || !view.gather_pages()? {
                    // tego, co zrobiła instrukcja, nie ma w dzienniku, a savepointy powstaną z niego na nowo
                    if locks.others_changed(self.owner) || !self.savepoints.is_empty() {
                        return Ok(After::Alone);
                    }
                    self.own_writer()?; // nikt inny nic nie zaczął, więc pisarz może zostać, a wynik jest dobry
                } else if view.has_draft() {
                    locks.declare(self.owner);
                }
                Ok(After::Done(value))
            }
        }
    }

    /// Pisarz z powrotem w ręku i zmiany przeniesione na najnowszy stan bazy. Poza brudnopisem nic nie robi.
    fn resume(&mut self) -> Result<()> {
        if !self.draft || self.failed {
            return Ok(());
        }
        let db = self.db;
        let result = (|| {
            let Some(view) = &mut self.view else { return Err(Error::TransactionAborted) };
            if view.is_parked() {
                db.tidy();
                db.locks.pass_gate(self.owner)?;
            }
            self.replayed += view.resume(db.pager.busy_timeout())?;
            view.set_holder(self.owner);
            Ok(())
        })();
        match result {
            Err(e) => {
                self.fail();
                Err(e)
            }
            Ok(()) if self.replayed > MAX_REPLAYED => self.solo(),
            Ok(()) => Ok(()),
        }
    }

    fn park(&mut self) {
        if self.draft
            && !self.held
            && let Some(v) = &mut self.view
        {
            v.park();
        }
    }

    /// Kończy brudnopis: czeka, aż skończą inni, i zatrzymuje pisarza do końca transakcji. Poza brudnopisem nic nie robi.
    fn solo(&mut self) -> Result<()> {
        if !self.draft {
            return Ok(());
        }
        let db = self.db;
        let timeout = db.pager.busy_timeout();
        self.replayed = 0;
        loop {
            let Some(view) = self.view.as_mut().filter(|_| !self.failed) else { return Err(Error::TransactionAborted) };
            view.park();
            let gate = db.locks.wait_alone(self.owner, timeout)?;
            view.resume(timeout)?;
            view.set_holder(self.owner);
            drop(gate);
            if !db.locks.others_changed(self.owner) {
                return self.own_writer();
            }
        }
    }

    /// Brudnopis z pisarzem w ręku staje się zwykłą transakcją.
    fn own_writer(&mut self) -> Result<()> {
        let Some(view) = &mut self.view else { return Err(Error::TransactionAborted) };
        if self.savepoints.is_empty() {
            view.stop_draft();
        } else {
            let place = |s: &SavepointMark| match s.pages {
                Pages::Draft(p) => p,
                Pages::Full(_) => draft::Place::default(),
            };
            let places: Vec<_> = self.savepoints.iter().map(place).collect();
            for (s, m) in self.savepoints.iter_mut().zip(view.settle_draft(&places)?) {
                s.pages = Pages::Full(m);
            }
        }
        self.draft = false;
        Ok(())
    }

    /// Wsad: do [`end_batch`](Self::end_batch) pisarz zostaje przy transakcji także między instrukcjami.
    #[doc(hidden)]
    pub fn start_batch(&mut self) {
        self.held = true;
    }

    #[doc(hidden)]
    pub fn end_batch(&mut self) {
        self.held = false;
        self.park();
    }

    /// Zatwierdza transakcję. Po powrocie zmiany widzą nowi czytelnicy, a w trybie
    /// [`SyncMode::Full`] są też trwałe (chyba że sesja ma `synchronous_commit = off`). Przy błędzie transakcja jest wycofana.
    ///
    /// Najpierw sprawdza ograniczenia `DEFERRABLE` odłożone do końca transakcji; naruszenie wycofuje ją z tym samym błędem,
    /// który dałaby instrukcja (`23503` albo `23505`).
    pub fn commit(mut self) -> Result<()> {
        let temporary = self.scope.current().temp().is_some_and(|t| t.is_active());
        if (!self.deferred.is_empty() || temporary) && !self.failed && self.view.is_some() {
            let db = self.db;
            self.savepoints.clear(); // nie ma już do czego wracać
            let started = self.started;
            let mut check = |view: &mut WriteView<'_>, scope: &mut Scope, deferred: &Mutex<Deferred>| db.sql.before_commit(view, &scope.current(), deferred, started);
            if !self.draft || self.draft_sql(&mut check, true)?.is_none() {
                self.sql(check)?;
            }
        }
        if self.drafted && !self.failed && self.view.is_some() {
            self.finish_draft()?;
        }
        match self.view.take() {
            Some(_) if self.failed => Err(Error::TransactionAborted), // Drop widoku = rollback
            Some(v) => {
                let settings = self.scope.current();
                let turn = settings.temp().and_then(|t| t.notifier.turn());
                if !v.is_parked() {
                    // Blokady wierszy zwalnia dopiero koniec bloku sesji. Nie wolno wcześniej, choć pisarz jest już wolny: kto na nie czeka, mógłby
                    // przeczytać wiersz ze snapshotu, w którym tego commitu jeszcze nie widać.
                    v.commit_as(settings.waits_for_disk(self.db.pager.sync_mode()))?;
                }
                if let Some(t) = turn {
                    t.publish();
                }
                self.scope.commit(); // przy błędzie Drop zakresu przywraca ustawienia sprzed transakcji
                Ok(())
            }
            None => Err(Error::TransactionAborted),
        }
    }

    /// Przed zatwierdzeniem: brudnopis na najnowszym stanie i zapisane stany sekwencji. Bez zmian pisarz nie jest potrzebny.
    fn finish_draft(&mut self) -> Result<()> {
        let db = self.db;
        if self.draft && !self.view()?.has_draft() && self.view()?.is_parked() {
            return Ok(());
        }
        self.resume()?;
        let view = self.view()?;
        view.stop_draft();
        db.sql.flush_sequences(view)
    }

    /// Wycofuje transakcję (to samo robi porzucenie jej bez `commit`).
    pub fn rollback(self) {}

    fn run<T>(&mut self, op: impl FnOnce(&mut BTree<&mut WriteView<'_>>) -> Result<T>) -> Result<T> {
        self.solo()?;
        self.view()?;
        let Some(view) = self.view.as_mut() else { return Err(Error::TransactionAborted) };
        self.failed = true; // jak w `sql`: panika nie może zostawić drzewa zmienionego do połowy
        let result = op(&mut BTree::new(view, Root::Kv));
        self.failed = false;
        if let Err(Error::Io(_) | Error::Corruption(_)) = &result {
            // Drzewo mogło zostać zmienione do połowy – bezpieczny stan to ostatni commit albo savepoint.
            self.fail();
        }
        result
    }
}

// Sterownik JDBC przekazuje połączenie (z otwartą transakcją i wynikiem zapytania) między wątkami,
// np. przez pulę połączeń. Gdyby któryś z tych typów przestał być `Send`, kompilacja się zatrzyma.
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Db>();
    send::<Session<'static>>();
    send::<ReadTransaction<'static>>();
    send::<Transaction<'static>>();
    send::<Rows<'static>>();
};
