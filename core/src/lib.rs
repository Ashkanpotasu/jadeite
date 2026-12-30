//! # Jadeite
//!
//! Embedded file-based database with PostgreSQL-dialect SQL ([`Db::execute`], [`Db::query`])
//! and a key-value API backed by B+-trees with ACID transactions, WAL, and MVCC.
//!
//! ```no_run
//! use std::sync::Arc;
//! use jadeite::Db;
//!
//! let db = Arc::new(Db::open("app.jdt")?); // Db can be shared across threads
//!
//! // Autocommit: each call is a separate durable transaction.
//! db.put(b"user:1", b"Alice")?;
//!
//! // Write transaction: all-or-nothing; one writer at a time (others wait up to busy_timeout).
//! let mut tx = db.begin()?;
//! tx.put(b"account:1", b"90")?;
//! tx.put(b"account:2", b"110")?;
//! tx.commit()?; // Dropping without commit rolls the transaction back.
//!
//! // Read transaction: consistent snapshot, unlimited concurrent readers, never blocks.
//! let r = db.read();
//! for item in r.prefix(b"user:") {
//!     let (k, v) = item?;
//!     println!("{:?} = {:?}", k, v);
//! }
//! # Ok::<(), jadeite::Error>(())
//! ```
//!
//! A `<name>-wal` file (e.g. `app.jdt-wal`) sits next to the database file and holds committed
//! transactions that have not yet been checkpointed. Do not delete it after a crash: reopening
//! the database replays committed transactions from it.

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
mod recover;
mod restore;
mod rowlock;
mod scratch;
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
pub use recover::{RecoverOptions, Recovered, recover};
pub use restore::{RestoreOptions, Restored, Until, prune_archive, restore};
pub use error::{Error, Result, SqlError};
pub use interrupt::Interrupt;
pub use page::PAGE_SIZE;
pub use script::{ImportOptions, Imported, Skipped};
pub use notify::Notification;
pub use session::Session;
pub use sql::{
    Array, ArrayType, BaseKind, BitString, Circle, ColumnInfo, DataType, Dimension, EnumLabel, GeoKind, Geometry, HalfVec, Hstore, Inet, IndexInfo, IndexMethod, IndexPart, Interval,
    IntervalFields, Json, Jsonb, KeyOpt, Line, Lquery, Ltree, Ltxtquery, Mac, Money, Multirange, Notice, Numeric, Point, Range, RangeKind, Record, Rect, Reg, RegKind, Row, Rows,
    SparseVec, StatementInfo, TimeTz, TsQuery, TsVector, Value, Vector, Xml, collect_notices,
};

/// Internal items used by the `jadeite-ffi` crate. Not part of the public API.
#[doc(hidden)]
pub mod __ffi {
    pub use crate::blob::BlobBuffer;
    pub use crate::interrupt::check_interrupt;
    pub use crate::script::Loader;
    pub use crate::session::refuse_login;
    pub use crate::sql::{
        Description, Mailbox, Open, Prepared, RowLock, RowsEnums, RowsZone, SavepointCommand, SessionHandle, SettingsMark, Settled, catalog_scope, parse_jsonpath, value_offset,
    };
}

use btree::{BTree, Root, Source};
use pager::{Pager, Snapshot, WriteView};
use session::{Scope, ScopeMark};
use rowlock::Keep;
use sql::{Deferred, Prepared, SessionHandle, Settings};
use storage::{FileStorage, MemStorage, Storage};

/// When a commit waits for a physical flush to storage (`fsync`).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SyncMode {
    /// Call `fsync` on every commit so committed transactions survive power loss.
    /// Safest and default. Concurrent commits share a single `fsync` (group commit).
    #[default]
    Full,
    /// Call `fsync` only on checkpoints: recent commits may be lost on power loss,
    /// but the database file is never corrupted. Much faster for small transactions.
    Normal,
}

/// Options for opening a database with [`Db::open_with`] or [`Db::memory_with`].
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct Options {
    /// Page cache size in 4 KiB pages. Defaults to 4096 pages (16 MiB).
    /// Also limits how many dirty pages a transaction buffers in memory before spilling to the WAL.
    pub cache_pages: usize,
    /// Durability mode for commits. Defaults to [`SyncMode::Full`].
    pub sync: SyncMode,
    /// How long [`Db::begin`] waits when another transaction is writing. Defaults to 10 seconds.
    pub busy_timeout: Duration,
    /// Encryption password. New databases opened with a password are encrypted (database file and WAL);
    /// existing encrypted databases require the password to open.
    ///
    /// ```no_run
    /// use jadeite::{Db, Options};
    /// let db = Db::open_with("app.jdt", Options::new().password("secret"))?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub password: Option<Password>,
    /// Compress values larger than roughly 1 KiB with LZ4 when doing so saves space.
    /// Enabled by default; disabling affects only subsequent writes.
    pub compression: bool,
    /// WAL archive directory for point-in-time recovery ([`restore`]).
    /// Must already exist when opening the database. Defaults to `None`.
    pub wal_archive: Option<PathBuf>,
    /// Enable concurrent writers: transactions started with [`Session::begin_concurrent`] hold the writer
    /// only for the duration of each statement and commit, using row locks in between. Defaults to `false`.
    pub concurrent_writes: bool,
}

impl Options {
    /// Creates default database options.
    pub fn new() -> Options {
        Options::default()
    }

    /// Sets the page cache size in 4 KiB pages.
    #[must_use]
    pub fn cache_pages(mut self, pages: usize) -> Options {
        self.cache_pages = pages;
        self
    }

    /// Sets the commit durability mode.
    #[must_use]
    pub fn sync(mut self, mode: SyncMode) -> Options {
        self.sync = mode;
        self
    }

    /// Sets how long write transactions wait for the writer lock.
    #[must_use]
    pub fn busy_timeout(mut self, timeout: Duration) -> Options {
        self.busy_timeout = timeout;
        self
    }

    /// Sets the encryption password for the database.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Options {
        self.password = Some(password.into());
        self
    }

    /// Enables or disables LZ4 compression for large values.
    #[must_use]
    pub fn compression(mut self, on: bool) -> Options {
        self.compression = on;
        self
    }

    /// Sets the WAL archive directory for point-in-time recovery.
    #[must_use]
    pub fn wal_archive(mut self, dir: impl Into<PathBuf>) -> Options {
        self.wal_archive = Some(dir.into());
        self
    }

    /// Enables or disables concurrent write transactions via [`Session::begin_concurrent`].
    #[must_use]
    pub fn concurrent_writes(mut self, on: bool) -> Options {
        self.concurrent_writes = on;
        self
    }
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

/// Encryption mode for a backup created with [`Db::backup_with`] or a recovered file created with [`recover`].
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub enum Encryption {
    /// Keep the source database encryption settings and password (backups also reuse the data key; recovery creates a fresh data key).
    #[default]
    Same,
    /// Write an unencrypted file.
    None,
    /// Encrypt the output with a fresh random data key protected by this password.
    Password(Password),
}

/// Options for creating a backup with [`Db::backup_with`].
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct BackupOptions {
    /// Encryption mode for the backup. Defaults to [`Encryption::Same`].
    pub encryption: Encryption,
}

impl BackupOptions {
    /// Creates default backup options.
    pub fn new() -> BackupOptions {
        BackupOptions::default()
    }

    /// Sets the backup encryption mode.
    #[must_use]
    pub fn encryption(mut self, encryption: Encryption) -> BackupOptions {
        self.encryption = encryption;
        self
    }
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

/// An open Jadeite database. The database file is locked exclusively against other processes and instances.
///
/// `Db` is `Send + Sync`: a single instance can be shared across threads (e.g. via `Arc<Db>`).
/// Readers ([`Db::read`]) never wait; by default a single writer ([`Db::begin`]) runs at a time.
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

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("encrypted", &self.is_encrypted()).finish_non_exhaustive()
    }
}

impl Db {
    /// Opens a database file, creating it if it does not exist.
    /// Any committed transactions left in the WAL file after a crash are replayed.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        Self::open_with(path, Options::default())
    }

    /// Opens a database file with custom [`Options`], creating it if it does not exist.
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

    /// Creates an empty in-memory database. SQL, transactions, and MVCC behave just like a file database,
    /// but data is discarded when `Db` is dropped. Contents can be written to disk with [`Db::backup_to`].
    ///
    /// ```
    /// let db = jadeite::Db::memory()?;
    /// db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn memory() -> Result<Db> {
        Self::memory_with(Options::default())
    }

    /// Returns whether the database file is encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.pager.is_encrypted()
    }

    /// Creates an empty in-memory database with custom [`Options`].
    /// Setting `password` or `wal_archive` returns `InvalidInput`; `sync` has no effect.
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

    /// Commit number of the latest committed transaction visible to new readers.
    /// Increments by 1 on each mutating transaction (and each restore point), persisting across restarts.
    /// Suitable as a target for [`Until::Commit`] during point-in-time recovery ([`restore`]).
    pub fn last_commit(&self) -> u64 {
        self.pager.last_commit()
    }

    /// Opens a read transaction at a consistent snapshot of the current state.
    /// Never blocks and never waits on writers.
    #[must_use]
    pub fn read(&self) -> ReadTransaction<'_> {
        ReadTransaction { snap: self.pager.snapshot(), db: self, started: sql::now(), session: None }
    }

    /// Starts a write transaction. Waits up to `busy_timeout` if another writer is active,
    /// then returns [`Error::Busy`].
    pub fn begin(&self) -> Result<Transaction<'_>> {
        let owner = rowlock::new_owner();
        Ok(Transaction::new(self.writer_alone(owner, None)?, self, owner))
    }

    /// Like [`Db::begin`], but returns [`Error::Busy`] immediately if another writer is active.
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

    /// Inserts or overwrites a key-value pair in an autocommit transaction.
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut tx = self.begin()?;
        tx.put(key, value)?;
        tx.commit()
    }

    /// Reads the value for `key` from a fresh snapshot.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        BTree::new(self.pager.snapshot().view(), Root::Kv).get(key)
    }

    /// Deletes `key` in an autocommit transaction. Returns `true` if the key existed.
    pub fn delete(&self, key: &[u8]) -> Result<bool> {
        let mut tx = self.begin()?;
        let existed = tx.delete(key)?;
        tx.commit()?;
        Ok(existed)
    }

    /// Executes a SQL statement that modifies data or schema in an autocommit transaction
    /// and returns the number of affected rows. Bind positional parameters (`$1`, `$2`, ...) via `params`.
    ///
    /// ```no_run
    /// # let db = jadeite::Db::open("app.jdt")?;
    /// db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL)", &[])?;
    /// db.execute("INSERT INTO users VALUES ($1, $2)", &[1.into(), "Alice".into()])?;
    /// for row in db.query("SELECT name FROM users WHERE id = $1", &[1.into()])? {
    ///     println!("{}", row?[0]);
    /// }
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    /// SQL tables and key-value entries written via [`Db::put`] are stored independently.
    ///
    /// `SET` and `RESET` require a [`Session`] ([`Db::session`]). `BACKUP TO 'path'` behaves like [`Db::backup_to`].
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

    /// Executes a `SELECT` query on a fresh snapshot and streams rows as they are iterated.
    /// The snapshot stays active until the returned [`Rows`] iterator is dropped.
    ///
    /// Also accepts DML statements with `RETURNING` and queries calling `nextval`, which run eagerly
    /// in their own write transaction.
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

    /// Lists indexes on all tables (including primary keys) in the current state, excluding other sessions' temporary tables.
    pub fn indexes(&self) -> Result<Vec<IndexInfo>> {
        self.sql.indexes(&mut self.pager.snapshot().view(), false, &Settings::default())
    }

    /// Parses and summarizes a SQL statement without executing it (parameter count, whether it returns rows,
    /// and whether it requires a write transaction). Syntax errors are reported here with character position.
    pub fn describe(&self, sql: &str) -> Result<StatementInfo> {
        self.sql.describe_with(&mut self.pager.snapshot().view(), sql)
    }

    /// Iterates over keys in the given range in ascending order using a fresh snapshot.
    #[must_use]
    pub fn range(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        let snap = self.pager.snapshot();
        Iter::new(Source::Snapshot { view: snap.view(), _guard: snap }, Root::Kv, start, end)
    }

    /// Iterates over all keys in ascending order.
    #[must_use]
    pub fn iter(&self) -> Iter<'_> {
        self.range(Bound::Unbounded, Bound::Unbounded)
    }

    /// Iterates over keys starting with `prefix`.
    #[must_use]
    pub fn prefix(&self, prefix: &[u8]) -> Iter<'_> {
        let snap = self.pager.snapshot();
        prefix_iter(Source::Snapshot { view: snap.view(), _guard: snap }, prefix)
    }

    /// Flushes committed transactions from the WAL into the main database file and truncates the WAL
    /// when no reader holds an older snapshot. Also serves as the durability barrier in [`SyncMode::Normal`].
    pub fn checkpoint(&self) -> Result<()> {
        self.pager.checkpoint()
    }

    /// Rotates the password of an encrypted database.
    /// Runtime is independent of database size because the password wraps only the data key.
    /// Earlier backups remain decryptable with the old password.
    pub fn change_password(&self, new: impl Into<Password>) -> Result<()> {
        self.pager.change_password(&new.into())
    }

    /// Writes a consistent online backup snapshot of the database to a new file at `path`.
    /// Readers and writers may continue running concurrently. Preserves the current encryption settings;
    /// use [`Db::backup_with`] to change them.
    ///
    /// Fails with `AlreadyExists` if `path` already exists.
    ///
    /// ```no_run
    /// # let db = jadeite::Db::open("app.jdt")?;
    /// db.backup_to("app-2026-12-09.jdt")?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn backup_to(&self, path: impl AsRef<Path>) -> Result<()> {
        self.backup_with(path, BackupOptions::default())
    }

    /// Writes a consistent online backup with custom [`BackupOptions`] (for example, encrypting an unencrypted database):
    ///
    /// ```no_run
    /// use jadeite::{BackupOptions, Db, Encryption};
    /// # let db = Db::open("app.jdt")?;
    /// db.backup_with("secure.jdt", BackupOptions::new().encryption(Encryption::Password("secret".into())))?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn backup_with(&self, path: impl AsRef<Path>, options: BackupOptions) -> Result<()> {
        backup::backup(self, path.as_ref(), options)
    }

    /// Checkpoints and closes the database, returning any I/O error.
    /// Dropping `Db` performs the same checkpoint but ignores errors.
    pub fn close(self) -> Result<()> {
        self.checkpoint()
    }

    /// Verifies the structural integrity of the database file at the current snapshot.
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

/// A read-only transaction observing a consistent snapshot taken when it started.
/// Unlimited concurrent readers may run without blocking writers or each other.
pub struct ReadTransaction<'db> {
    snap: Snapshot<'db>,
    db: &'db Db,
    /// Wynik `now()` w całej transakcji.
    started: i64,
    /// Sesja, z której pochodzi (ustawienia `SET`); `None` = [`Db::read`].
    session: Option<SessionHandle>,
}

impl std::fmt::Debug for ReadTransaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadTransaction").finish_non_exhaustive()
    }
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

    /// Checks structural integrity at this snapshot.
    pub fn check_integrity(&self) -> Result<TreeStats> {
        sql::check_database(self.snap.view(), &self.db.sql)
    }

    /// Lists indexes visible at this snapshot. See [`Db::indexes`].
    pub fn indexes(&self) -> Result<Vec<IndexInfo>> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.indexes(&mut self.snap.view(), false, &settings)
    }

    /// Typy parametrów `$n` i kolumny wyniku instrukcji bez jej wykonania (sterownik JDBC). Typ parametru daje wartość z `params`, a dla NULL-a – miejsce
    /// w instrukcji; parametr bez kontekstu to tekst.
    #[doc(hidden)]
    pub fn describe_for_ffi(&self, sql: &str, params: &[Value]) -> Result<sql::Description> {
        let settings = self.session.as_ref().map(SessionHandle::current).unwrap_or_default();
        self.db.sql.describe_in(&mut self.snap.view(), false, sql, params, &settings)
    }

    /// Wartości parametrów zależne od typu oczekiwanego przez instrukcję (sterownik JDBC) – patrz [`Open`].
    #[doc(hidden)]
    pub fn settle(&self, sql: &str, params: &mut [Value], open: Vec<(usize, sql::Open)>, settled: &mut sql::Settled) -> Result<()> {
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

    /// Executes a `SELECT` or `SHOW` query against this snapshot. See [`Db::query`].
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

/// A read-write transaction. Changes remain private until [`Transaction::commit`],
/// and dropping the transaction without committing rolls it back automatically.
///
/// Validation errors (`KeyTooLarge`, `ValueTooLarge`) leave the transaction usable;
/// I/O errors or corruption abort it immediately, returning [`Error::TransactionAborted`] on subsequent calls.
#[must_use = "transactions roll back when dropped without calling commit()"]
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

impl std::fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction").field("failed", &self.failed).finish_non_exhaustive()
    }
}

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

    /// Creates a savepoint named `name` (like SQL `SAVEPOINT name`). Subsequent errors still abort further statements until [`Transaction::rollback_to`] is called.
    ///
    /// ```
    /// let db = jadeite::Db::memory()?;
    /// db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    /// let mut tx = db.begin()?;
    /// tx.execute("INSERT INTO t VALUES (1)", &[])?;
    /// tx.savepoint("a")?;
    /// assert!(tx.execute("INSERT INTO t VALUES (1)", &[]).is_err()); // duplicate key
    /// tx.rollback_to("a")?;
    /// tx.execute("INSERT INTO t VALUES (2)", &[])?;
    /// tx.commit()?; // rows 1 and 2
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

    /// Rolls back data, schema, and session-setting changes made after `name`, leaving the savepoint itself active.
    /// Usable after a statement error. Unknown names fail with SQLSTATE `3B001`.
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

    /// Releases savepoint `name` and any savepoints created after it while keeping their changes.
    /// Unknown names fail with SQLSTATE `3B001`.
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
    fn savepoint_command(&mut self, c: &sql::SavepointCommand) -> Result<()> {
        match c {
            sql::SavepointCommand::Create(name) => self.savepoint(name),
            sql::SavepointCommand::RollbackTo(name) => self.rollback_to(name),
            sql::SavepointCommand::Release(name) => self.release(name),
        }
    }

    /// Przygotowuje instrukcję w transakcji: błąd składni przerywa ją jak każdy błąd, a po błędzie
    /// przechodzi tylko `ROLLBACK TO SAVEPOINT`.
    fn prepare(&mut self, sql: &str, params: &[Value]) -> Result<sql::Prepared> {
        if self.view.is_none() {
            return Err(Error::TransactionAborted);
        }
        match self.db.sql.prepare(sql, params) {
            Ok(p) if self.failed && !matches!(p.savepoint(), Some(sql::SavepointCommand::RollbackTo(_))) => Err(Error::TransactionAborted),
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

    /// Deletes a key. Returns `true` if it existed.
    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        self.run(|t| t.delete(key))
    }

    /// Iterates over keys in the given range, including uncommitted writes from this transaction.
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

    /// Executes a SQL statement modifying data or schema in this transaction and returns the affected row count.
    ///
    /// As in PostgreSQL, any SQL error aborts the transaction until `rollback` or [`Transaction::rollback_to`].
    /// `SET` persists on the owning [`Session`] (reverted on rollback); `SET LOCAL` lasts until transaction end.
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

    /// Executes a `SELECT` query (or DML with `RETURNING`) observing uncommitted changes from this transaction.
    /// Results are materialized eagerly so errors surface immediately and rows can be consumed while issuing further writes.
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

    /// Lists indexes including schema changes made in this transaction. See [`Db::indexes`].
    pub fn indexes(&mut self) -> Result<Vec<IndexInfo>> {
        let db = self.db;
        self.sql(|view, scope, _| {
            let private = view.schema_changed();
            db.sql.indexes(view, private, &scope.current())
        })
    }

    /// Jak [`ReadTransaction::describe_for_ffi`], ze zmianami schematu tej transakcji. Błąd ją przerywa, jak każdy błąd SQL.
    #[doc(hidden)]
    pub fn describe_for_ffi(&mut self, sql: &str, params: &[Value]) -> Result<sql::Description> {
        let db = self.db;
        self.sql(|view, scope, _| {
            let private = view.schema_changed();
            db.sql.describe_in(view, private, sql, params, &scope.current())
        })
    }

    /// Jak [`ReadTransaction::settle`], ze zmianami schematu tej transakcji. Niczego nie zapisuje i jej nie przerywa.
    #[doc(hidden)]
    pub fn settle(&mut self, sql: &str, params: &mut [Value], open: Vec<(usize, sql::Open)>, settled: &mut sql::Settled) -> Result<()> {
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

    /// Commits the transaction after verifying any deferred `DEFERRABLE` constraints.
    /// In [`SyncMode::Full`] mode changes are durable on return unless `synchronous_commit = off`.
    /// On error the transaction is rolled back.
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

    /// Rolls back the transaction (dropping without calling `commit` does the same).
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
    fn sync<T: Sync>() {}
    send::<Db>();
    send::<Session<'static>>();
    send::<ReadTransaction<'static>>();
    send::<Transaction<'static>>();
    send::<Rows<'static>>();
    send::<Iter<'static>>();
    sync::<Db>();
    sync::<Session<'static>>();
    sync::<Error>();
    sync::<Value>();
    sync::<Row>();
};
